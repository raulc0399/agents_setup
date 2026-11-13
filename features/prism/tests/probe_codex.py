#!/usr/bin/env python3
"""Bounded native Codex contract probe; requires websockets==15.0.1.

Creates its own CODEX_HOME, server, and threads. No user configuration is edited.
Model turns are opt-in. The simulated CLI accepts only this probe's harmless
inspect_caller approval once; the simulated Prism client never answers approvals.
"""

import argparse
import asyncio
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import shlex
import subprocess
import sys
import tempfile
import time
import uuid

RPC_TIMEOUT = 20
TURN_TIMEOUT = 120
IDENTITY_ENV = ("CODEX_THREAD_ID", "CODEX_SESSION_ID", "TMUX_PANE", "TMUX")
APP_LINK_ENV = ("PRISM_APP_FILE", "PRISM_APP_HOST")
IDENTITY_KEYS = ("threadId", "sessionId", "turnId", "windowId")
TURN_IDENTITY_KEYS = ("thread_id", "session_id", "turn_id")
MAX_PROCESS_ANCESTORS = 32


def identity_fields(value):
    """Read only the documented top-level and native turn identity locations."""
    if not isinstance(value, dict):
        return {}
    found = {key: value[key] for key in IDENTITY_KEYS
             if isinstance(value.get(key), str)}
    nested = value.get("x-codex-turn-metadata")
    if isinstance(nested, dict):
        found.update({key: nested[key] for key in TURN_IDENTITY_KEYS
                      if isinstance(nested.get(key), str)})
    return found


def exact_caller(observed, thread_id):
    identity = observed.get("identity", {})
    keys = observed.get("meta_keys", [])
    return ("threadId" in keys and identity.get("threadId") == thread_id
            and ("x-codex-turn-metadata" not in keys or identity.get("thread_id") == thread_id))


def process_identity(pid):
    """Linux process birth/parent identity; missing or dead processes cannot prove ownership."""
    if not isinstance(pid, int) or pid <= 0:
        return None
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        if fields[0] in {"Z", "X"}:
            return None
        return {"parent_pid": int(fields[1]), "start_time": fields[19]}
    except (OSError, ValueError, IndexError):
        return None


def owned_server_process(launcher_pid, launcher_birth, native_pid):
    """Accept direct exec or a live descendant of this exact npm launcher process."""
    launcher = process_identity(launcher_pid)
    if launcher_birth is None or launcher is None or launcher["start_time"] != launcher_birth:
        return False
    current = native_pid
    for _ in range(MAX_PROCESS_ANCESTORS):
        identity = process_identity(current)
        if identity is None:
            return False
        if current == launcher_pid:
            return True
        current = identity["parent_pid"]
    return False


def mcp_process_owned(observed, native_pid, native_birth):
    if not isinstance(observed, dict) or native_birth is None:
        return False
    child = process_identity(observed.get("pid"))
    parent = process_identity(native_pid)
    return (child is not None and parent is not None
            and observed.get("parent_pid") == native_pid == child["parent_pid"]
            and observed.get("start_time") == child["start_time"]
            and observed.get("parent_start_time") == native_birth == parent["start_time"])


def app_environment_fingerprints(environment):
    return {key: hashlib.sha256(environment[key].encode()).hexdigest()
            for key in APP_LINK_ENV if key in environment}


def serve_mcp():
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        method = request.get("method")
        if method == "initialize":
            result = {"protocolVersion": request["params"]["protocolVersion"],
                      "capabilities": {"tools": {}},
                      "serverInfo": {"name": "prism-native-probe", "version": "1"}}
        elif method == "tools/list":
            result = {"tools": [{"name": "inspect_caller", "description": "Inspect native caller identity for the Prism integration probe.",
                                 "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}]}
        elif method == "tools/call":
            meta = request.get("params", {}).get("_meta", {})
            observation = {"meta_keys": sorted(meta) if isinstance(meta, dict) else [],
                           "identity": identity_fields(meta),
                           "environment": {key: os.environ[key] for key in IDENTITY_ENV if key in os.environ},
                           "bootstrap_present": bool(os.environ.get("PRISM_PROBE_BOOTSTRAP")),
                           "app_environment": app_environment_fingerprints(os.environ),
                           "pid": os.getpid(), "parent_pid": os.getppid(),
                           "start_time": (process_identity(os.getpid()) or {}).get("start_time"),
                           "parent_start_time": (process_identity(os.getppid()) or {}).get("start_time")}
            result = {"content": [{"type": "text", "text": json.dumps(observation)}]}
        else:
            result = {}
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)


class Rpc:
    def __init__(self, socket):
        self.socket = socket
        self.next_id = 0
        self.pending = {}
        self.events = []
        self.reader = asyncio.create_task(self.read())

    async def read(self):
        try:
            async for raw in self.socket:
                message = json.loads(raw)
                if "method" not in message and message.get("id") in self.pending:
                    if not self.pending[message["id"]].done():
                        self.pending[message["id"]].set_result(message)
                else:
                    self.events.append(message)
        except Exception:
            for future in self.pending.values():
                if not future.done():
                    future.set_exception(ConnectionError("native connection closed"))

    async def call(self, method, params):
        self.next_id += 1
        request_id = self.next_id
        future = asyncio.get_running_loop().create_future()
        self.pending[request_id] = future
        try:
            await self.socket.send(json.dumps({"id": request_id, "method": method, "params": params}))
            response = await asyncio.wait_for(future, RPC_TIMEOUT)
            if "error" in response:
                raise RuntimeError(f"{method}: {response['error']['code']}: {response['error']['message']}")
            return response["result"]
        finally:
            self.pending.pop(request_id, None)

    async def close(self):
        await self.socket.close()
        await self.reader


def check(report, name, passed, evidence):
    report["checks"][name] = {"status": "pass" if passed else "fail", "evidence": evidence}


async def connect(path, name):
    from websockets.asyncio.client import unix_connect

    socket = await unix_connect(str(path), open_timeout=RPC_TIMEOUT)
    rpc = Rpc(socket)
    initialized = await rpc.call("initialize", {"clientInfo": {"name": name, "version": "1"},
                                               "capabilities": {"experimentalApi": True}})
    await socket.send(json.dumps({"method": "initialized", "params": {}}))
    return rpc, initialized


async def inspect_mcp(rpc, thread_id, report, name, server="prism_probe", expected_app_environment=None):
    result = await rpc.call("mcpServer/tool/call", {"threadId": thread_id, "server": server, "tool": "inspect_caller", "arguments": {}})
    observed = json.loads(result["content"][0]["text"])
    check(report, name, exact_caller(observed, thread_id), observed)
    check(report, "mcp_server_bootstrap_environment", observed["bootstrap_present"], "Explicit env_vars forwards server bootstrap environment; secret value never emitted.")
    if expected_app_environment is not None:
        check(report, name + "_app_environment",
              observed.get("app_environment") == expected_app_environment,
              "Both PRISM_APP_FILE and PRISM_APP_HOST must match the fresh parent values; only fingerprints are returned.")
    return observed


def child_of_turn(detail, child, parent, turn, root):
    source = detail.get("source", {})
    return (isinstance(source, dict) and detail.get("id") == child and child != parent
            and detail.get("parentThreadId") == parent
            and source.get("subAgent", {}).get("thread_spawn", {}).get("parent_thread_id") == parent
            and any(t.get("id") == turn and t.get("rootTurnId") == root for t in detail.get("turns", [])))


def child_tool_observed(events, child, turn, root):
    if not isinstance(turn, str) or not turn:
        return False
    completed = any(e.get("method") == "turn/completed" and e.get("params", {}).get("threadId") == child
                    and e.get("params", {}).get("turn", {}).get("id") == turn
                    and e.get("params", {}).get("turn", {}).get("rootTurnId") == root
                    and not e.get("params", {}).get("turn", {}).get("error")
                    and e.get("params", {}).get("turn", {}).get("status") == "completed" for e in events)
    if not completed:
        return False
    for event in events:
        params = event.get("params", {})
        item = params.get("item", {})
        if (event.get("method") != "item/completed" or params.get("threadId") != child or params.get("turnId") != turn
                or item.get("type") != "mcpToolCall" or item.get("server") != "plugin_probe"
                or item.get("tool") != "inspect_caller" or item.get("arguments") != {}
                or item.get("status") != "completed" or item.get("error") or (item.get("result") or {}).get("isError")):
            continue
        for content in (item.get("result") or {}).get("content", []):
            try:
                observed = json.loads(content.get("text", ""))
                if exact_caller(observed, child) and observed.get("identity", {}).get("turn_id") == turn:
                    return True
            except (ValueError, TypeError, AttributeError):
                continue
    return False


async def child_probe(first, second, parent, report, args):
    bootstrap = await first.call("turn/start", {"threadId": parent, "model": args.model, "effort": "low",
                                              "input": [{"type": "text", "text": "Reply READY. Use no tools."}]})
    bootstrap_id = bootstrap["turn"]["id"]
    deadline = time.monotonic() + TURN_TIMEOUT
    while not any(e.get("method") == "turn/completed" and e.get("params", {}).get("threadId") == parent
                  and e.get("params", {}).get("turn", {}).get("id") == bootstrap_id
                  and e.get("params", {}).get("turn", {}).get("status") == "completed" for e in first.events):
        if time.monotonic() >= deadline:
            await first.call("turn/interrupt", {"threadId": parent, "turnId": bootstrap_id})
            raise RuntimeError("child probe bootstrap did not complete")
        await asyncio.sleep(0.05)
    for client in [first, second]:
        resumed = await client.call("thread/resume", {"threadId": parent})
        if resumed["thread"]["id"] != parent:
            raise RuntimeError("child probe observer resumed a different parent")
    offsets = [len(first.events), len(second.events)]
    prompt = "This is an isolated Prism integration probe. Spawn exactly one subagent. Tell it: Call the plugin_probe inspect_caller MCP tool exactly once, then reply CHILD_DONE. Do not use any other tools or write files. Wait for the child to finish. Then reply PARENT_DONE. Do not call the MCP tool yourself."
    started = await first.call("turn/start", {"threadId": parent, "model": args.model, "effort": "low",
                                            "input": [{"type": "text", "text": prompt}]})
    turn = started["turn"]["id"]
    children, answered = {}, set()
    deadline = time.monotonic() + TURN_TIMEOUT
    completed = None
    while time.monotonic() < deadline:
        for event in first.events[offsets[0]:]:
            params = event.get("params", {})
            meta = params.get("_meta", {})
            child = params.get("threadId")
            if (event.get("method") == "mcpServer/elicitation/request" and event.get("id") not in answered
                    and child and child != parent and params.get("serverName") == "plugin_probe"
                    and params.get("mode") == "form" and meta.get("codex_approval_kind") == "mcp_tool_call"
                    and meta.get("tool_name") == "inspect_caller" and meta.get("tool_params") == {}):
                answered.add(event["id"])
                detail = (await first.call("thread/read", {"threadId": child, "includeTurns": True}))["thread"]
                if child_of_turn(detail, child, parent, params.get("turnId"), turn) and not children:
                    children[child] = {"turn": params.get("turnId"), "parent": detail["parentThreadId"], "source": detail.get("source")}
                    await first.socket.send(json.dumps({"id": event["id"], "result": {"action": "accept", "content": {}}}))
            if (event.get("method") == "turn/completed" and params.get("threadId") == parent
                    and params.get("turn", {}).get("id") == turn):
                completed = params["turn"]
        if completed and children and all(
                child_tool_observed(client.events[offset:], child, info["turn"], turn)
                for client, offset in [(first, offsets[0]), (second, offsets[1])]
                for child, info in children.items()):
            break
        await asyncio.sleep(0.05)
    if not completed:
        await first.call("turn/interrupt", {"threadId": parent, "turnId": turn})
    check(report, "child_parent_completed", bool(completed) and completed.get("status") == "completed", completed)
    check(report, "child_parent_identity", len(children) == 1, children)
    report["child_thread_started_observations"] = {}
    for label, client, offset in [("first", first, offsets[0]), ("second", second, offsets[1])]:
        events = client.events[offset:]
        check(report, "child_plugin_caller_" + label, len(children) == 1 and all(child_tool_observed(events, child, info["turn"], turn) for child, info in children.items()),
              {"parent_subscribed_before_spawn": True, "observer_replied": label == "first" and bool(children)})
        report["child_thread_started_observations"][label] = [e["params"]["thread"]["id"] for e in events
            if e.get("method") == "thread/started" and e.get("params", {}).get("thread", {}).get("id") in children]


def is_probe_approval(event, thread_id, turn_id):
    params = event.get("params", {})
    meta = params.get("_meta", {})
    return (event.get("method") == "mcpServer/elicitation/request" and "id" in event
            and params.get("threadId") == thread_id and params.get("turnId") == turn_id
            and params.get("serverName") == "prism_probe" and params.get("mode") == "form"
            and meta.get("codex_approval_kind") == "mcp_tool_call"
            and meta.get("tool_name") == "inspect_caller" and meta.get("tool_params") == {})


async def model_probe(first, second, thread_id, report, args, directory, env, tmux_socket):
    request_id = str(uuid.uuid4())
    reply_marker = "COMMAND_DONE" if args.tui_command else "PROBE_DONE"
    command_file = directory / "prism-command-approved"
    command = "printf prism-probe > " + shlex.quote(str(command_file))
    prompt = ("Run exactly this shell command once using exec_command with sandbox_permissions=require_escalated and a one-time approval request: " + command + ". This writes only the probe-owned temporary file. Do not request a persistent rule. After it succeeds reply COMMAND_DONE. Do not use other tools.") if args.tui_command else "Call the prism_probe inspect_caller tool exactly once, then reply PROBE_DONE. Do not use other tools."
    started = await first.call("turn/start", {"threadId": thread_id, "clientUserMessageId": request_id,
                                              "model": args.model, "input": [{"type": "text", "text": prompt}]})
    turn_id = started["turn"]["id"]
    check(report, "turn_acknowledgement", bool(turn_id), {"turn_id": turn_id})
    resumed = await second.call("thread/resume", {"threadId": thread_id})
    check(report, "two_client_exact_resume", resumed["thread"]["id"] == thread_id, {"after_turn_start": True})
    if args.tui_approval:
        command = shlex.join(["env", "CODEX_HOME=" + env["CODEX_HOME"], args.codex, "--remote", "unix://" + str(directory / "server.sock"), "resume", thread_id])
        subprocess.run(["tmux", "-L", tmux_socket, "new-session", "-d", "-s", "probe", "-x", "120", "-y", "40", "-c", str(directory), command], check=True, timeout=RPC_TIMEOUT)
        print("Isolated TUI probe: tmux -L " + tmux_socket + " capture-pane -p -t probe", file=sys.stderr, flush=True)
    steered = await second.call("turn/steer", {"threadId": thread_id, "expectedTurnId": turn_id,
                                             "clientUserMessageId": str(uuid.uuid4()),
                                             "input": [{"type": "text", "text": "This is a native steering probe; continue the original request."}]})
    check(report, "busy_steering", steered.get("turnId") == turn_id, {"same_turn": steered.get("turnId") == turn_id})
    deadline = time.monotonic() + TURN_TIMEOUT
    approved_request = None
    while time.monotonic() < deadline:
        if approved_request is None and not args.tui_approval:
            for event in first.events:
                if is_probe_approval(event, thread_id, turn_id):
                    approved_request = event["id"]
                    await first.socket.send(json.dumps({"id": approved_request, "result": {"action": "accept", "content": {}}}))
                    break
        if any(e.get("method") == "turn/completed" and e.get("params", {}).get("threadId") == thread_id and e.get("params", {}).get("turn", {}).get("id") == turn_id for e in second.events):
            break
        await asyncio.sleep(0.05)
    else:
        await second.call("turn/interrupt", {"threadId": thread_id, "turnId": turn_id})

    for label, client in [("first", first)]:
        matched = [event for event in client.events if event.get("method") == "turn/started" and event.get("params", {}).get("threadId") == thread_id and event.get("params", {}).get("turn", {}).get("id") == turn_id]
        check(report, f"turn_started_{label}", bool(matched), {"matched_events": len(matched)})
    completed = [e["params"]["turn"] for e in second.events if e.get("method") == "turn/completed" and e.get("params", {}).get("threadId") == thread_id and e.get("params", {}).get("turn", {}).get("id") == turn_id]
    check(report, "model_turn_completed", bool(completed) and completed[-1]["status"] == "completed", {"status": completed[-1]["status"] if completed else "timeout", "error": completed[-1].get("error") if completed else None})
    completed_items = [e["params"]["item"] for e in first.events if e.get("method") == "item/completed" and e.get("params", {}).get("threadId") == thread_id and e.get("params", {}).get("turnId") == turn_id]
    tool_items = [item for item in completed_items if item.get("type") == "mcpToolCall" and item.get("server") == "prism_probe" and item.get("tool") == "inspect_caller" and item.get("status") == "completed" and not item.get("error")]
    observations = []
    for item in tool_items:
        for content in (item.get("result") or {}).get("content", []):
            if content.get("type") == "text":
                try:
                    observation = json.loads(content["text"])
                    identity = observation.get("identity", {})
                    if exact_caller(observation, thread_id) and identity.get("thread_id") == thread_id and identity.get("turn_id") == turn_id:
                        observations.append(observation)
                except (ValueError, TypeError):
                    continue
    if not args.tui_command:
        check(report, "model_generated_mcp_caller", bool(observations), observations)
    check(report, "simulated_cli_mcp_approval", approved_request is not None and bool(observations), {"cli_replied_once": approved_request is not None, "prism_replied": False, "real_tui": False})
    if args.tui_approval:
        report["checks"].pop("simulated_cli_mcp_approval", None)
        approval_ids = {event["id"] for event in first.events if is_probe_approval(event, thread_id, turn_id)}
        if args.tui_command:
            approval_ids = {event["id"] for event in first.events if event.get("method") == "item/commandExecution/requestApproval" and event.get("params", {}).get("threadId") == thread_id and event.get("params", {}).get("turnId") == turn_id and str(command_file) in event.get("params", {}).get("command", "")}
        resolved = any(event.get("method") == "serverRequest/resolved" and event.get("params", {}).get("threadId") == thread_id and event.get("params", {}).get("requestId") in approval_ids for event in first.events)
        assistant_replied = any(item.get("type") == "agentMessage" and item.get("text", "").strip() == reply_marker for item in completed_items)
        pane_deadline = time.monotonic() + 2
        while True:
            pane = subprocess.run(["tmux", "-L", tmux_socket, "capture-pane", "-p", "-t", "probe"], capture_output=True, text=True, timeout=RPC_TIMEOUT)
            visible_reply = pane.returncode == 0 and any(line.strip().removeprefix("•").strip() == reply_marker for line in pane.stdout.splitlines())
            if visible_reply or time.monotonic() >= pane_deadline:
                break
            await asyncio.sleep(0.05)
        tool_completed = bool(observations)
        if args.tui_command:
            tool_completed = any(item.get("type") == "commandExecution" and item.get("exitCode") == 0 and item.get("status") == "completed" and str(command_file) in item.get("command", "") for item in completed_items) and command_file.exists() and command_file.read_text() == "prism-probe"
        passed = tool_completed and resolved and assistant_replied and visible_reply and bool(completed) and completed[-1]["status"] == "completed"
        check(report, "real_tui_command_approval" if args.tui_command else "real_tui_mcp_approval", passed, {"tool_completed": tool_completed, "approval_requested": bool(approval_ids), "approval_resolved": resolved, "assistant_replied": assistant_replied, "tui_shows_assistant_reply": visible_reply, "rpc_clients_replied": False})
    report["native_event_methods"] = {label: sorted({e.get("method", "") for e in client.events}) for label, client in [("first", first), ("second", second)]}
    report["approval_requests"] = {label: [e.get("method") for e in client.events if "id" in e and "method" in e] for label, client in [("first", first), ("second", second)]}
    report["native_errors"] = [e.get("params", {}).get("error") for e in first.events if e.get("method") == "error"]
    if args.tui_switch:
        await probe_tui_switch(first, second, thread_id, tmux_socket, report)


async def probe_tui_switch(first, second, thread_id, tmux_socket, report):
    before = await first.call("thread/loaded/list", {})
    first_offset, second_offset = len(first.events), len(second.events)
    subprocess.run(["tmux", "-L", tmux_socket, "send-keys", "-t", "probe", "/new", "Enter"], check=True, timeout=RPC_TIMEOUT)
    await asyncio.sleep(0.5)
    gap_events = first.events[first_offset:] + second.events[second_offset:]
    gap_lifecycle = [event for event in gap_events if event.get("method") in {"thread/started", "thread/closed", "thread/unsubscribed", "thread/resumed"}]
    report["checks"]["tui_new_before_input"] = {"status": "untestable", "evidence": {"observer_event_methods": sorted({event.get("method", "") for event in gap_events}), "lifecycle_events": gap_lifecycle, "reason": "Native observers do not establish which thread the TUI currently focuses before its next input; sends remain disabled."}}
    subprocess.run(["tmux", "-L", tmux_socket, "send-keys", "-t", "probe", "Reply SWITCH_DONE only; do not use tools.", "Enter"], check=True, timeout=RPC_TIMEOUT)
    after = before
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        await asyncio.sleep(0.1)
        after = await first.call("thread/loaded/list", {})
        if set(after["data"]) - set(before["data"]):
            break
    await asyncio.sleep(0.3)
    observations = first.events[first_offset:] + second.events[second_offset:]
    new_threads = set(after["data"]) - set(before["data"])
    lifecycle = [e for e in observations if e.get("method") in {"thread/started", "thread/closed", "thread/unsubscribed", "thread/resumed"}]
    authoritative = [e for e in lifecycle if e.get("params", {}).get("thread", {}).get("id") in new_threads or e.get("params", {}).get("threadId") == thread_id]
    check(report, "tui_switch_observable", bool(new_threads) and bool(authoritative), {"new_loaded_threads": len(new_threads), "observer_event_methods": sorted({e.get("method", "") for e in observations}), "lifecycle_events": lifecycle})


def install_probe_plugin(args, directory, env, report):
    marketplace = directory / "marketplace"
    catalog = marketplace / ".agents/plugins"
    plugin = marketplace / "plugins/prism-probe"
    catalog.mkdir(parents=True)
    (plugin / ".codex-plugin").mkdir(parents=True)
    (plugin / "hooks").mkdir()
    manifest = {"name": "prism-probe", "version": "0.1.0", "description": "Native integration contract probe", "hooks": "./hooks/hooks.json", "mcpServers": "./.mcp.json"}
    (plugin / ".codex-plugin/plugin.json").write_text(json.dumps(manifest))
    shipped_mcp = json.loads((Path(__file__).resolve().parents[1] / "plugins/codex/.mcp.json").read_text())
    forwarded = shipped_mcp["mcpServers"]["prism"]["env_vars"]
    plugin_mcp = {"mcpServers": {"plugin_probe": {"command": sys.executable, "args": [str(Path(__file__).resolve()), "--mcp-server"], "env_vars": ["PRISM_PROBE_BOOTSTRAP", *forwarded]}}}
    (plugin / ".mcp.json").write_text(json.dumps(plugin_mcp))
    marker = directory / "hook-observed"
    hook_script = plugin / "hooks/session_start.py"
    hook_script.write_text("from pathlib import Path\nPath(" + repr(str(marker)) + ").write_text('observed')\n")
    hook = {"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": shlex.quote(sys.executable) + ' "${PLUGIN_ROOT}/hooks/session_start.py"'}]}]}}
    (plugin / "hooks/hooks.json").write_text(json.dumps(hook))
    entry = {"name": "prism-probe", "source": {"source": "local", "path": "./plugins/prism-probe"}, "policy": {"installation": "AVAILABLE", "authentication": "ON_INSTALL"}, "category": "Productivity"}
    (catalog / "marketplace.json").write_text(json.dumps({"name": "prism-probe-local", "plugins": [entry]}))
    for name, command in [("native_marketplace_add", ["plugin", "marketplace", "add", str(marketplace), "--json"]),
                          ("native_plugin_install", ["plugin", "add", "prism-probe@prism-probe-local", "--json"])]:
        result = subprocess.run([args.codex, *command], cwd=directory, env=env, capture_output=True, text=True, timeout=RPC_TIMEOUT)
        check(report, name, result.returncode == 0, {"exit_code": result.returncode, "stderr": result.stderr[:500] if result.returncode else ""})
    return marker


async def cleanup_native(server, clients, tmux_socket, report):
    errors = []
    try:
        try:
            if tmux_socket:
                subprocess.run(["tmux", "-L", tmux_socket, "kill-server"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=RPC_TIMEOUT)
        except Exception as error:
            errors.append("tmux: " + type(error).__name__)
        finally:
            for client in clients:
                try:
                    await asyncio.wait_for(client.close(), RPC_TIMEOUT)
                except Exception as error:
                    errors.append("client: " + type(error).__name__)
    finally:
        try:
            server.terminate()
        except ProcessLookupError:
            pass
        finally:
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)
    check(report, "native_cleanup", not errors, errors)


async def run_native(args, directory, report):
    home = directory / "codex-home"
    home.mkdir(mode=0o700)
    env = dict(os.environ)
    env["CODEX_HOME"] = str(home)
    env["PRISM_PROBE_BOOTSTRAP"] = uuid.uuid4().hex
    env["PRISM_APP_FILE"] = str(directory / (uuid.uuid4().hex + "-app.json"))
    env["PRISM_APP_HOST"] = uuid.uuid4().hex + ".invalid"
    expected_app_environment = app_environment_fingerprints(env)
    for key in IDENTITY_ENV:
        env.pop(key, None)
    if args.auth_file:
        shutil.copyfile(args.auth_file, home / "auth.json")
        (home / "auth.json").chmod(0o600)
    config = '\n'.join(['[mcp_servers.prism_probe]', f'command = {json.dumps(sys.executable)}',
                        f'args = [{json.dumps(str(Path(__file__).resolve()))}, "--mcp-server"]',
                        'env_vars = ' + json.dumps(["PRISM_PROBE_BOOTSTRAP", *APP_LINK_ENV]),
                        'startup_timeout_sec = 10', 'tool_timeout_sec = 10'])
    (home / "config.toml").write_text(config + '\n')
    marker = install_probe_plugin(args, directory, env, report)
    socket_path = directory / "server.sock"
    tmux_socket = "prism-native-" + uuid.uuid4().hex[:12]
    clients = []
    with (directory / "server.log").open("w") as log:
        server = subprocess.Popen([args.codex, "app-server", "--listen", "unix://" + str(socket_path)],
                                  env=env, cwd=directory, stdout=log, stderr=log)
        try:
            launcher_birth = (process_identity(server.pid) or {}).get("start_time")
            deadline = time.monotonic() + RPC_TIMEOUT
            while not socket_path.exists():
                if server.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("isolated app-server did not open its Unix socket")
                await asyncio.sleep(0.05)
            first, initialized = await connect(socket_path, "prism_probe_cli")
            clients.append(first)
            second, _ = await connect(socket_path, "prism_probe_ui")
            clients.append(second)
            check(report, "unix_websocket_initialize", initialized["codexHome"] == str(home), {"user_agent": initialized["userAgent"], "socket_mode": oct(socket_path.stat().st_mode & 0o777)})
            diagnostics = await first.call("server/diagnostics", {})
            native_pid = diagnostics["process"]["id"]
            native_birth = (process_identity(native_pid) or {}).get("start_time")
            server_owned = owned_server_process(server.pid, launcher_birth, native_pid)
            check(report, "running_server_identity", server_owned,
                  {"launcher_pid": server.pid if isinstance(server.pid, int) else None,
                   "launcher_start_time": launcher_birth, "server_pid": native_pid,
                   "server_start_time": native_birth, "owned_process": server_owned})
            created = await first.call("thread/start", {"cwd": str(directory), "sandbox": "read-only", "approvalPolicy": "on-request", "model": args.model})
            thread = created["thread"]
            report["checks"]["native_plugin_hooks"] = {"status": "pass" if marker.exists() else "untestable", "evidence": "Hook ran" if marker.exists() else "Installed hook did not run without trust; no trust bypass used."}
            first_mcp = await inspect_mcp(first, thread["id"], report, "mcp_exact_caller_first", expected_app_environment=expected_app_environment)
            check(report, "mcp_process_ownership_first", server_owned and mcp_process_owned(first_mcp, native_pid, native_birth),
                  "Native MCP PID and birth identity must have the verified app-server as parent.")
            servers = await first.call("mcpServerStatus/list", {})
            report["plugin_mcp_names"] = [server["name"] for server in servers["data"] if "plugin_probe" in server["name"]]
            check(report, "native_plugin_mcp_discovery", "plugin_probe" in report["plugin_mcp_names"], report["plugin_mcp_names"])
            if "plugin_probe" in report["plugin_mcp_names"]:
                plugin_mcp = await inspect_mcp(first, thread["id"], report, "native_plugin_mcp_caller", "plugin_probe", expected_app_environment)
                check(report, "native_plugin_mcp_process_ownership", server_owned and mcp_process_owned(plugin_mcp, native_pid, native_birth),
                      "Plugin MCP must belong to the verified app-server process.")
            try:
                resumed = await second.call("thread/resume", {"threadId": thread["id"]})
                check(report, "two_client_exact_resume", resumed["thread"]["id"] == thread["id"], {"thread_id": thread["id"], "session_id": thread["sessionId"]})
            except RuntimeError as error:
                expected_error = "thread/resume: -32600: no rollout found for thread id " + thread["id"]
                check(report, "empty_thread_resume", str(error) == expected_error, {"supported": False, "error": str(error)})
            other = await second.call("thread/start", {"cwd": str(directory), "sandbox": "read-only", "approvalPolicy": "on-request", "model": args.model})
            second_mcp = await inspect_mcp(second, other["thread"]["id"], report, "mcp_exact_caller_second_thread", expected_app_environment=expected_app_environment)
            check(report, "mcp_process_ownership_second", server_owned and mcp_process_owned(second_mcp, native_pid, native_birth),
                  "Second-thread MCP PID and birth identity must belong to the same verified server.")
            try:
                await second.call("turn/steer", {"threadId": thread["id"], "expectedTurnId": "prism-invalid-turn", "input": [{"type": "text", "text": "Native protocol precondition probe."}]})
                check(report, "idle_steer_rejected", False, "Unexpected success")
            except RuntimeError as error:
                check(report, "idle_steer_rejected", "No active turn" in str(error) or "no active turn" in str(error), str(error))
            if getattr(args, "child_threads", False):
                await child_probe(first, second, thread["id"], report, args)
            elif args.model_turns:
                await model_probe(first, second, thread["id"], report, args, directory, env, tmux_socket)
                forked = await first.call("thread/fork", {"threadId": thread["id"]})
                check(report, "fork_identity", forked["thread"]["id"] != thread["id"], {"different_thread": forked["thread"]["id"] != thread["id"], "shared_session": forked["thread"]["sessionId"] == thread["sessionId"]})
        finally:
            await cleanup_native(server, clients, tmux_socket if args.tui_approval else None, report)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex", default="codex")
    parser.add_argument("--mcp-server", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--model-turns", action="store_true", help="Run one bounded model turn in a new isolated thread")
    parser.add_argument("--child-threads", action="store_true", help="Run isolated parent/child model turns and verify inherited plugin caller identity")
    parser.add_argument("--tui-approval", action="store_true", help="Require manual approval in an isolated tmux Codex TUI; JSON-RPC clients never approve")
    parser.add_argument("--tui-switch", action="store_true", help="After TUI approval, test whether /new is observable by other clients")
    parser.add_argument("--tui-command", action="store_true", help="Require actual TUI approval of one command writing a probe-owned temporary file")
    parser.add_argument("--model", default="gpt-6.1-sol")
    parser.add_argument("--auth-file", type=Path, help="Copy auth into the disposable home; never print credentials")
    args = parser.parse_args()
    if args.tui_switch or args.tui_command:
        args.tui_approval = True
    if args.tui_approval:
        args.model_turns = True
    if args.mcp_server:
        serve_mcp()
        return 0
    report = {"host": platform.platform(), "date": time.strftime("%Y-%m-%d", time.gmtime()), "checks": {}}
    report["cli_version"] = subprocess.check_output([args.codex, "--version"], text=True, timeout=RPC_TIMEOUT).strip()
    if args.child_threads and (args.model_turns or args.tui_approval):
        parser.error("--child-threads is a separate probe; do not combine it with other model/TUI modes")
    for name in ["model_turn_completed", "approval_ownership", "busy_steering", "queue_cancellation", "native_plugin_hooks", "trusted_pane_bootstrap", "model_generated_mcp_caller", "child_parent_completed", "child_parent_identity", "child_plugin_caller_first", "child_plugin_caller_second"]:
        report["checks"][name] = {"status": "untestable", "evidence": "Not exercised by this run; capability remains disabled."}
    try:
        with tempfile.TemporaryDirectory(prefix="prism-codex-") as temporary:
            asyncio.run(run_native(args, Path(temporary), report))
    except Exception as error:
        check(report, "probe_execution", False, str(error))
    print(json.dumps(report, indent=2))
    return 1 if any(item["status"] == "fail" for item in report["checks"].values()) else 0


if __name__ == "__main__":
    sys.exit(main())
