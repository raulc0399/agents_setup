"""Regression tests for native evidence attribution and probe cleanup."""

import json
import asyncio
import io
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, Mock, patch

import probe_codex as probe


def native_events():
    observation = {"meta_keys": ["threadId", "x-codex-turn-metadata"], "identity": {"threadId": "thread", "thread_id": "thread", "turn_id": "turn"}}
    item = {"type": "mcpToolCall", "server": "prism_probe", "tool": "inspect_caller", "status": "completed", "error": None,
            "result": {"content": [{"type": "text", "text": json.dumps(observation)}]}}
    return [
        {"id": 17, "method": "mcpServer/elicitation/request", "params": {"threadId": "thread", "turnId": "turn", "serverName": "prism_probe", "mode": "form", "_meta": {"codex_approval_kind": "mcp_tool_call", "tool_name": "inspect_caller", "tool_params": {}}}},
        {"method": "serverRequest/resolved", "params": {"threadId": "thread", "requestId": 17}},
        {"method": "item/completed", "params": {"threadId": "thread", "turnId": "turn", "item": item}},
        {"method": "item/completed", "params": {"threadId": "thread", "turnId": "turn", "item": {"type": "agentMessage", "text": "PROBE_DONE"}}},
        {"method": "turn/completed", "params": {"threadId": "thread", "turn": {"id": "turn", "status": "completed"}}},
    ]


class EvidenceTests(unittest.IsolatedAsyncioTestCase):
    async def run_model(self, events, pane="• PROBE_DONE\n"):
        first = SimpleNamespace(events=events, call=AsyncMock(return_value={"turn": {"id": "turn"}}))
        second = SimpleNamespace(events=events, call=AsyncMock(side_effect=[{"thread": {"id": "thread"}}, {"turnId": "turn"}]))
        args = SimpleNamespace(model="test-model", tui_approval=True, tui_switch=False, tui_command=False, codex="codex")
        report = {"checks": {}}
        with patch.object(probe.subprocess, "run", return_value=SimpleNamespace(stdout=pane, returncode=0)):
            await probe.model_probe(first, second, "thread", report, args, Path("/tmp/probe"), {"CODEX_HOME": "/tmp/probe/home"}, "test")
        return report["checks"]

    async def test_correlated_approval_and_assistant_reply_pass(self):
        checks = await self.run_model(native_events())
        self.assertEqual(checks["real_tui_mcp_approval"]["status"], "pass")

    async def test_prompt_echo_without_approval_does_not_pass(self):
        events = native_events()[2:3] + native_events()[4:]
        checks = await self.run_model(events, "› Call inspect_caller, then reply PROBE_DONE.\n")
        self.assertEqual(checks["real_tui_mcp_approval"]["status"], "fail")

    async def test_each_approval_evidence_component_is_required(self):
        for omitted in [0, 1, 3]:
            with self.subTest(omitted=omitted):
                events = native_events()
                del events[omitted]
                checks = await self.run_model(events)
                self.assertEqual(checks["real_tui_mcp_approval"]["status"], "fail")

    async def test_prompt_echo_does_not_count_as_rendered_assistant_reply(self):
        checks = await self.run_model(native_events(), "› Call inspect_caller, then reply PROBE_DONE.\n")
        self.assertEqual(checks["real_tui_mcp_approval"]["status"], "fail")

    async def test_unrelated_tool_results_do_not_prove_caller(self):
        for location, field, value in [("params", "threadId", "other"), ("params", "turnId", "other"), ("item", "server", "other"), ("item", "tool", "other")]:
            with self.subTest(field=field):
                events = native_events()
                target = events[2]["params"]
                if location == "item":
                    target = target["item"]
                target[field] = value
                checks = await self.run_model(events)
                self.assertEqual(checks["model_generated_mcp_caller"]["status"], "fail")

    async def test_native_turn_metadata_must_match(self):
        events = native_events()
        content = events[2]["params"]["item"]["result"]["content"][0]
        observation = json.loads(content["text"])
        observation["identity"]["turn_id"] = "other-turn"
        content["text"] = json.dumps(observation)
        checks = await self.run_model(events)
        self.assertEqual(checks["model_generated_mcp_caller"]["status"], "fail")


class CallerIdentityTests(unittest.IsolatedAsyncioTestCase):
    async def test_exact_caller_rejects_session_environment_and_conflicting_nested_identity(self):
        for identity, environment, keys in [
            ({"sessionId": "thread"}, {}, ["sessionId"]),
            ({"threadId": "other"}, {"CODEX_THREAD_ID": "thread"}, ["threadId"]),
            ({"threadId": "thread", "thread_id": "other"}, {}, ["threadId", "x-codex-turn-metadata"]),
            ({"threadId": "thread"}, {}, ["threadId", "x-codex-turn-metadata"]),
        ]:
            observation = {"identity": identity, "environment": environment, "meta_keys": keys, "bootstrap_present": True}
            rpc = SimpleNamespace(call=AsyncMock(return_value={"content": [{"text": json.dumps(observation)}]}))
            report = {"checks": {}}
            await probe.inspect_mcp(rpc, "thread", report, "caller")
            self.assertEqual(report["checks"]["caller"]["status"], "fail")

    async def test_exact_caller_accepts_native_thread_with_optional_consistent_turn_metadata(self):
        for nested in [False, True]:
            observation = {"identity": {"threadId": "thread"}, "environment": {}, "meta_keys": ["threadId"], "bootstrap_present": True}
            if nested:
                observation["identity"]["thread_id"] = "thread"
                observation["meta_keys"].append("x-codex-turn-metadata")
            rpc = SimpleNamespace(call=AsyncMock(return_value={"content": [{"text": json.dumps(observation)}]}))
            report = {"checks": {}}
            await probe.inspect_mcp(rpc, "thread", report, "caller")
            self.assertEqual(report["checks"]["caller"]["status"], "pass")


class AppEnvironmentTests(unittest.IsolatedAsyncioTestCase):
    async def test_both_exact_forwarded_values_are_required(self):
        expected = probe.app_environment_fingerprints({"PRISM_APP_FILE": "/tmp/pairing.json", "PRISM_APP_HOST": "probe.invalid"})
        for observed, passed in [(expected, True), ({}, False), (None, False),
                                 ({"PRISM_APP_FILE": expected["PRISM_APP_FILE"]}, False),
                                 ({"PRISM_APP_HOST": expected["PRISM_APP_HOST"]}, False),
                                 ({**expected, "PRISM_APP_FILE": "wrong"}, False),
                                 ({**expected, "PRISM_APP_HOST": "wrong"}, False)]:
            with self.subTest(observed=observed):
                observation = {"identity": {"threadId": "thread"}, "meta_keys": ["threadId"],
                               "bootstrap_present": True, "app_environment": observed}
                rpc = SimpleNamespace(call=AsyncMock(return_value={"content": [{"text": json.dumps(observation)}]}))
                report = {"checks": {}}
                await probe.inspect_mcp(rpc, "thread", report, "plugin", "plugin_probe", expected)
                self.assertEqual(report["checks"]["plugin_app_environment"]["status"], "pass" if passed else "fail")

    def test_mcp_reports_only_app_value_fingerprints(self):
        environment = {"PRISM_APP_FILE": "abc", "PRISM_APP_HOST": "abc", "UNRELATED_SECRET": "private"}
        request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {}}
        output = io.StringIO()
        with patch.dict(probe.os.environ, environment, clear=True), patch.object(probe.sys, "stdin", io.StringIO(json.dumps(request) + "\n")), patch.object(probe.sys, "stdout", output):
            probe.serve_mcp()
        observed = json.loads(json.loads(output.getvalue())["result"]["content"][0]["text"])
        digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        self.assertEqual(observed["app_environment"], {"PRISM_APP_FILE": digest, "PRISM_APP_HOST": digest})
        self.assertNotIn("private", output.getvalue())


class ProcessIdentityTests(unittest.TestCase):
    def test_direct_exec_and_wrapper_descendant_are_owned(self):
        identities = {10: {"parent_pid": 1, "start_time": "100"}, 11: {"parent_pid": 10, "start_time": "101"}, 12: {"parent_pid": 11, "start_time": "102"}, 99: {"parent_pid": 1, "start_time": "90"}}
        with patch.object(probe, "process_identity", side_effect=identities.get):
            self.assertTrue(probe.owned_server_process(10, "100", 10))
            self.assertTrue(probe.owned_server_process(10, "100", 12))
            self.assertFalse(probe.owned_server_process(10, "100", 99))
            self.assertFalse(probe.owned_server_process(10, "old-birth", 12))
            self.assertFalse(probe.owned_server_process(10, "100", 404))

    def test_mcp_parent_and_both_birth_identities_are_required(self):
        identities = {10: {"parent_pid": 1, "start_time": "100"}, 11: {"parent_pid": 10, "start_time": "101"}}
        observation = {"pid": 11, "parent_pid": 10, "start_time": "101", "parent_start_time": "100"}
        with patch.object(probe, "process_identity", side_effect=identities.get):
            self.assertTrue(probe.mcp_process_owned(observation, 10, "100"))
            for key, value in [("pid", 99), ("parent_pid", 99), ("start_time", "old"), ("parent_start_time", "old")]:
                self.assertFalse(probe.mcp_process_owned({**observation, key: value}, 10, "100"))

    def test_arbitrary_nested_metadata_cannot_replace_native_thread_identity(self):
        identity = probe.identity_fields({"threadId": "wrong", "arbitrary": {"threadId": "target", "thread_id": "target"}})
        self.assertEqual(identity, {"threadId": "wrong"})


class ChildEvidenceTests(unittest.TestCase):
    def test_child_parent_source_and_root_must_all_match(self):
        detail = {"id": "child", "parentThreadId": "parent", "source": {"subAgent": {"thread_spawn": {"parent_thread_id": "parent"}}}, "turns": [{"id": "turn", "rootTurnId": "root"}]}
        self.assertTrue(probe.child_of_turn(detail, "child", "parent", "turn", "root"))
        for path in [("id",), ("parentThreadId",), ("source", "subAgent", "thread_spawn", "parent_thread_id"), ("turns", 0, "id"), ("turns", 0, "rootTurnId")]:
            changed = json.loads(json.dumps(detail))
            target = changed
            for key in path[:-1]:
                target = target[key]
            target[path[-1]] = "unrelated"
            self.assertFalse(probe.child_of_turn(changed, "child", "parent", "turn", "root"))

    def test_child_tool_requires_exact_successful_correlated_result(self):
        events = native_events()[2:]
        events[0]["params"]["item"].update(server="plugin_probe", arguments={})
        events[-1]["params"]["turn"]["rootTurnId"] = "root"
        self.assertTrue(probe.child_tool_observed(events, "thread", "turn", "root"))
        paths = [(0, "params", "threadId"), (0, "params", "turnId"), (0, "params", "item", "server"), (0, "params", "item", "tool"), (0, "params", "item", "status"), (0, "params", "item", "error"), (0, "params", "item", "arguments"), (-1, "params", "turn", "id"), (-1, "params", "turn", "rootTurnId"), (-1, "params", "turn", "status"), (-1, "params", "turn", "error")]
        for path in paths:
            changed = json.loads(json.dumps(events))
            target = changed
            for key in path[:-1]:
                target = target[key]
            target[path[-1]] = "unrelated"
            self.assertFalse(probe.child_tool_observed(changed, "thread", "turn", "root"), path)
        for field in ["threadId", "thread_id", "turn_id"]:
            changed = json.loads(json.dumps(events))
            content = changed[0]["params"]["item"]["result"]["content"][0]
            observed = json.loads(content["text"])
            observed["identity"][field] = "unrelated"
            content["text"] = json.dumps(observed)
            self.assertFalse(probe.child_tool_observed(changed, "thread", "turn", "root"))


class ChildObserverTimingTests(unittest.IsolatedAsyncioTestCase):
    async def test_child_probe_waits_for_the_second_observer(self):
        events = native_events()[2:]
        events[0]["params"]["item"].update(server="plugin_probe", arguments={})
        events[-1]["params"]["turn"]["rootTurnId"] = "root"
        first = SimpleNamespace(events=[], socket=SimpleNamespace())
        second = SimpleNamespace(events=[], call=AsyncMock(return_value={"thread": {"id": "parent"}}))
        started = 0

        async def call(method, params):
            nonlocal started
            if method == "thread/resume":
                return {"thread": {"id": "parent"}}
            if method == "thread/read":
                return {"thread": {"id": "thread", "parentThreadId": "parent", "source": {"subAgent": {"thread_spawn": {"parent_thread_id": "parent"}}}, "turns": [{"id": "turn", "rootTurnId": "root"}]}}
            self.assertEqual(method, "turn/start")
            started += 1
            if started == 1:
                first.events.append({"method": "turn/completed", "params": {"threadId": "parent", "turn": {"id": "bootstrap", "status": "completed"}}})
                return {"turn": {"id": "bootstrap"}}
            approval = native_events()[0]
            approval["params"]["serverName"] = "plugin_probe"
            first.events.append(approval)
            return {"turn": {"id": "root"}}

        async def approve(response):
            first.events.extend(events)
            first.events.append({"method": "turn/completed", "params": {"threadId": "parent", "turn": {"id": "root", "status": "completed"}}})
            asyncio.get_running_loop().call_later(0.1, second.events.extend, events)

        first.call = call
        first.socket.send = approve
        report = {"checks": {}}
        await probe.child_probe(first, second, "parent", report, SimpleNamespace(model="test"))
        self.assertEqual(report["checks"]["child_plugin_caller_second"]["status"], "pass")


class LifecycleTests(unittest.IsolatedAsyncioTestCase):
    async def test_missing_plugin_discovery_fails_probe(self):
        for names in [[], ["unrelated_plugin_probe"]]:
            report, _, _ = await self.run_native(plugin_names=names)
            self.assertEqual(report["checks"].get("native_plugin_mcp_discovery", {}).get("status"), "fail")

    async def test_exact_plugin_discovery_is_required(self):
        report, _, _ = await self.run_native(plugin_names=["plugin_probe"])
        self.assertEqual(report["checks"]["native_plugin_mcp_discovery"]["status"], "pass")
        self.assertIn("native_plugin_mcp_process_ownership", report["checks"])

    async def run_native(self, *, tui=False, close_error=False, resume_error=None, tmux_timeout=False, plugin_names=()):
        first = SimpleNamespace(close=AsyncMock(side_effect=RuntimeError("close failed") if close_error else None),
                                call=AsyncMock(side_effect=[{"process": {"id": 42}}, {"thread": {"id": "thread", "sessionId": "thread"}}, {"data": [{"name": name} for name in plugin_names]}]))
        second = SimpleNamespace(close=AsyncMock(), call=AsyncMock(side_effect=[resume_error or RuntimeError("thread/resume: -32600: no rollout found for thread id thread"), {"thread": {"id": "other"}}, RuntimeError("turn/steer: -32600: no active turn to steer")]))
        server = Mock()
        args = SimpleNamespace(auth_file=None, codex="codex", model="test", model_turns=False, tui_approval=tui)
        report = {"checks": {}}
        with tempfile.TemporaryDirectory() as path:
            directory = Path(path)
            (directory / "server.sock").touch()
            initialized = {"codexHome": str(directory / "codex-home"), "userAgent": "probe/1"}
            with patch.object(probe, "install_probe_plugin", return_value=directory / "absent"), patch.object(probe, "connect", AsyncMock(side_effect=[(first, initialized), (second, initialized)])), patch.object(probe, "inspect_mcp", AsyncMock()), patch.object(probe.subprocess, "Popen", return_value=server), patch.object(probe.subprocess, "run", side_effect=subprocess.TimeoutExpired("tmux", 20) if tmux_timeout else None):
                try:
                    await probe.run_native(args, directory, report)
                except (RuntimeError, subprocess.TimeoutExpired):
                    pass
        return report, server, second

    async def test_positive_unowned_server_pid_fails_identity(self):
        report, _, _ = await self.run_native()
        self.assertEqual(report["checks"]["running_server_identity"]["status"], "fail")

    async def test_client_close_failure_does_not_skip_server_cleanup(self):
        _, server, second = await self.run_native(close_error=True)
        server.terminate.assert_called_once()
        server.wait.assert_called()
        second.close.assert_awaited_once()

    async def test_tmux_timeout_does_not_skip_server_cleanup(self):
        _, server, second = await self.run_native(tui=True, tmux_timeout=True)
        server.terminate.assert_called_once()
        server.wait.assert_called()
        second.close.assert_awaited_once()

    async def test_expected_empty_thread_rejection_is_successful_negative_check(self):
        report, _, _ = await self.run_native()
        self.assertEqual(report["checks"]["empty_thread_resume"]["status"], "pass")

    async def test_unexpected_resume_error_fails(self):
        report, _, _ = await self.run_native(resume_error=RuntimeError("thread/resume: -32603: database unavailable"))
        self.assertEqual(report["checks"]["empty_thread_resume"]["status"], "fail")


if __name__ == "__main__":
    unittest.main()
