# Prism validation

Validation uses Linux `/proc`, Debian 12 aarch64, tmux 3.3a, Codex CLI/app-server
0.167.0, Claude Code 2.1.319, Node 24.22.2, and Rust 1.99.1. Native automatic
Start/Steer/Queue remain disabled for both agents; none of these checks clears
the Codex conversation-switch gate or supplies Claude request-to-turn correlation.

Codex release result (f476550): **100 Rust tests, 16 Python probe regressions,
9 release-binary lifecycle tests**, formatting, Clippy and release build passed.
`cargo install --locked --path . --root "$HOME/.local"` installed Prism 0.1.0;
`prism@prism-local` 0.1.0 is installed and enabled in the user's Codex home.

Batch 7 of `docs/app-plan.md` (2026-11-10) removed the terminal UI, the tmux
requirement and the `prism --agent` launcher; the Prism desktop app replaces the
pane. The real Codex and Claude loops and the tmux attachment check below were
made with those parts and stay as the record of what they showed; see
"Attachment without tmux" for the current checks.

Claude integration result (2026-11-09): **116 Rust tests** (7 Claude adapter
contract tests, 4 Claude package tests, lifecycle and agent-separation tests),
**16 Codex probe regressions, 9 Codex lifecycle tests, 4 Claude lifecycle
tests**, formatting, Clippy with warnings denied and the release build passed
after the independent review fixes. The host's development toolchain is wiped on
container restart; reinstall it per `docs/development-setup.md` first.

## Codex MCP recovery (2026-11-13)

On Codex 0.169.0, recreating the container removed `~/.local/bin/prism` while
preserving the plugin in the mounted Codex home. The session log reported
`MCP server startup failed server_name="prism"` with
`No such file or directory (os error 2)`. Restoring the release binary made a
standalone initialize/tools-list check pass, but the existing conversation still
omitted the failed MCP client; `/mcp` inventory alone did not recover it.

After the user was instructed to disable Prism in `/plugins`, wait, and enable
it again, the native tools became available in this same conversation. A real
`prism_status` call returned `state: "connected"`, `host: "host.docker.internal"`,
`port: 7717`, `pairing_found: true`, and `error: null`. This closes the remaining
handover point 8 without a CLI/container restart. The completed handover document
was removed; installation and recovery instructions live in
`plugins/codex/README.md`. Earlier pending-restart notes below describe the state
at the time of those checks.

## Codex desktop pairing and environment (2026-11-13)

Handover points 5 and 4 passed in the Codex container on branch `prism-app`, with
Codex CLI/app-server 0.167.0 and app protocol 3.

| Check | Observed result |
| --- | --- |
| Host pairing mount | `/proc/self/mountinfo` maps host `/rc/.codex` to `/home/node/.codex`; `~/.codex/prism/app.json` is readable JSON with fields `port` and `token`, mode 0600. |
| Live host app | A WebSocket `hello` with a fresh nonce to `host.docker.internal:7717` received protocol-3 `welcome`; its HMAC-SHA256 proof matched the mounted token. The check closed before session authentication and created no tab or content. No token was printed. |
| Native environment forwarding | `tests/probe_codex.py` installed its probe plugin in a disposable Codex home, using the shipped `.mcp.json` `env_vars`. Both fresh override values matched in the plugin MCP child and both configured-thread MCP children; only fingerprints were returned. Exact native caller and process ownership checks passed. |
| Existing conversation environment | Both overrides were unset in the running Prism MCP process; the default pairing path and host apply. This absence was not counted as forwarding evidence. |
| Installation | `CARGO_BUILD_JOBS=2 cargo build --locked --release` passed; `install -m 755 target/release/prism ~/.local/bin/prism` installed an identical binary. The pinned Rust 1.99.1 and system GCC/archiver worked without the older Zig fallback. |
| Plugin refresh | The cached skill still described tmux. `codex plugin add prism@prism-local --json` refreshed it; cached `.mcp.json` and `skills/prism/SKILL.md` match the repository byte for byte. Codex restart remains pending. |

Full validation passed: `cargo fmt --all --check`,
`cargo clippy --locked --workspace --all-targets -- -D warnings`, and
`cargo test --locked --workspace --all-targets` (209 Rust tests) from
`features/prism`; `cargo test --locked -p prism-app-host --all-targets`
(74 tests) and `bash ui-tests/run.sh` (11 check suites and screenshots) from
`features/prism/app`. Changes are limited to Codex probes and documentation.

The no-model probe exited 0 and all 23 Python probe regressions passed, including
missing/mismatched override rejection and redaction of the MCP observation.
No model turn or hook trust was used. The real publish/Ask/drop/undo/close/reopen/
bookmark loop and Ask/Explain delivery remain open; the live-app check above
establishes pairing and reachability only.

## Real Codex desktop loop (2026-11-13)

The native Prism tools in this conversation published document
`ffd24728-9a04-4678-b027-26e52e34936c`, titled "Codex integration validation".
The user operated the real host app; each result below was read back through the
same conversation's native MCP tools. The existing bridge reported `connected`
to `host.docker.internal:7717` with its pairing file found and no error.

| Check | Observed result |
| --- | --- |
| Publish | Three integration items appeared in the app; native inspection returned revision 1 with stable IDs and orders 0, 1, 2. |
| Ask without typed text | The user clicked Ask on item 3, "Question delivery". `prism_questions` listed and retrieved request `01a1d66b-2432-7513-a782-d05f2a555a6e` with the exact item reference, body/source quote and revision-1 snapshot; `intent` was absent/null and no answer was recorded. Retrieval followed the user's "asked" message, not an automatic notification. |
| Drop | App Drop set item 3's `archived` flag at revision 2, preserving its ID, body and order 2. |
| Undo | App Undo restored `archived: false` at revision 3 and kept the same item number. |
| Close | App Close produced revision 4 with `closed: true` in both document inspection and the summary list. |
| Reopen and bookmark | After the user reopened and bookmarked item 3, inspection returned revision 6, `closed: false`, and bookmark `be7ae775-472b-4588-99c3-c07da148983e` pointing to that item; the summary showed one bookmark. |
| Shared-question persistence | The original Ask still returned the same revision-1 frozen snapshot after drop, undo, close, reopen and bookmark. |

Handover point 6 is closed. The user confirmed Codex had not restarted; point 8
remains open until the final installed binary and refreshed skill are loaded in a
new MCP process. This loop did not claim automatic Ask/Explain delivery.

## Codex Ask and Explain handoff (2026-11-13)

Handover points 7 and 9 use the explicit delivery route documented in
`docs/codex-integration.md`: the app shows a selectable exact-request prompt,
which the user sends in the publishing Codex conversation. No automatic prompt
insertion or wakeup is claimed. The request and explanation stay in the bridge
store; the panel reconstructs the handoff from shared questions after a reload.

The user clicked Explain on item 3 of "Codex integration validation" and sent
`Explain Prism request 01a1d672-599c-72df-9a01-2a1d2fea3b34.` in this conversation.
Native `prism_questions` returned `intent: explain`, the exact item ID and its
revision-6 snapshot. `prism_answer` recorded the explanation; a second retrieval
returned it unchanged, and the user confirmed it was visible in the host app.
The earlier ordinary Ask remained a reference-only request, with no recorded
answer.

UI regressions cover Codex Ask/Explain, selected quotes, distinct exact-ID prompts,
reconstruction from shared state, answers replacing handoff instructions, and
multi-item diagram selection without a focused item. Manual Explain waits beyond
ten minutes and retains its arrival notice; ended Codex sessions clear that
tracking. Claude retains its existing delivery and answer-arrival behavior,
including an answer observed together with an ended session. The new enabled-Explain,
selection, delayed-answer and Claude-preservation regressions each failed before
their corresponding changes.

`bash ui-tests/run.sh` passed all 11 suites on the final handoff implementation and
generated its screenshots. A separate 1280x800 handoff preview was inspected:
the exact-request prompts are selectable and wrap within the item panel.

## Codex status tool (2026-11-13)

Handover point 3 is closed. Eight MCP tests and three binary attachment tests
passed. They cover the empty status schema, rejection of unknown/routing arguments
and missing native metadata, first-call attachment with no documents, diagnostics
for a missing pairing file, and refusal of a foreign thread without retiring the
bound conversation. The new status-schema regression failed before implementation.
The Claude schema-parity check excludes only this Codex-specific tool; Claude's
five content tools and native `/prism` command are unchanged.

The final installed release's fresh stdio `tools/list` reports six tools, including
`prism_status`. Cached `.mcp.json` and `skills/prism/SKILL.md` match the repository.
Discovery of the new tool in this already-running conversation awaits the Codex
restart in point 8.

## Codex cleanup and final validation (2026-11-13)

Handover points 1 and 2 are closed. Read-only review found no remaining callers
of `CodexAdapter` or `AgentKind::label()`. `connect_unix` is byte-for-byte identical
in `src/io.rs`; its backlog regression still verifies prompt failure with a full
listener, and the bridge continues to distinguish refused, live and full sockets.
The adapter's dependencies were checked for other users; none needed removal.

The combined final implementation passed every required command:

| Location | Command | Result |
| --- | --- | --- |
| `features/prism` | `cargo fmt --all --check` | PASS |
| `features/prism` | `cargo clippy --locked --workspace --all-targets -- -D warnings` | PASS |
| `features/prism` | `cargo test --locked --workspace --all-targets` | PASS: 199 tests |
| `features/prism/app` | `cargo test --locked -p prism-app-host --all-targets` | PASS: 74 tests |
| `features/prism/app` | `bash ui-tests/run.sh` | PASS: all 11 suites and screenshots |
| `features/prism` | `cargo build --locked --release` | PASS; installed to `~/.local/bin/prism` |

The Rust total changes from 209 to 199: the adapter module contained 13 tests,
its socket regression was retained in `src/io.rs`, and two status tests were
added. The earlier 23 Python probe regressions and native no-model environment
probe also passed. Initial narrow attachment runs immediately after rebuilding
hit a transient `start Prism bridge: No such file or directory`; unchanged reruns
and the final full run passed. Mounted-filesystem executable visibility is
suspected, not established; no startup change was made for it.

Independent read-only reviews covered status routing, socket relocation and the
UI handoff. The delayed Codex-answer and Claude-preservation findings were fixed
and their regressions passed. Only handover point 8 remains open: restart Codex
to load the final installed tool schema and skill, then verify `prism_status` in
the resumed conversation. Nothing was pushed.

## Automated checks

From `features/prism/`, with the compiler environment in
`docs/development-setup.md`:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
cargo build --locked
python3 -m venv /tmp/prism-validation-venv
/tmp/prism-validation-venv/bin/pip install websockets==15.0.1
/tmp/prism-validation-venv/bin/python -m unittest discover -s tests -p probe_codex_test.py
/tmp/prism-validation-venv/bin/python tests/probe_codex.py
PRISM_BINARY=target/debug/prism python3 tests/attachment.py
python3 tests/probe_claude.py
```

Native protocol evidence comes from `probe_codex.py` and the real-model loops
below. The default native probe creates its own Codex home/server and does not
make model requests.

`attachment.py` uses a temporary project, real Prism processes and the real
installed `claude` CLI in print mode (`--plugin-dir plugins/claude`, isolated
`CLAUDE_CONFIG_DIR`, no login, no model request), without tmux and without
model usage; see "Attachment without tmux". `probe_claude.py` records the native
mod runtime facts in `docs/claude-integration.md`.

## Real Codex loop

The completed-app check used a temporary project and temporary `CODEX_HOME`,
copied authentication with mode 0600, and installed the shipped native package
there. It used the actual `prism --agent codex --project PATH --detach` launcher,
ordinary Codex TUI, private app-server, bundled MCP process, bridge and real UI.
The model was `gpt-6.1-sol`; this check consumes model usage.

| Check | Observed result |
| --- | --- |
| Publication and caller binding | A real model called `prism_publish` with two nodes and a directed relationship; native metadata bound the exact TUI thread and opened the right-hand pane. |
| Approval ownership | Each publication/retrieval received one-time Allow in the Codex TUI. Observer RPC clients never answered approvals; no persistent allow rule was created. |
| Shared actions | UI acceptance, archive and undo advanced the same document through revisions 4, 5 and 6; the archived node and relationship were restored. |
| Share retrieval | UI explicit Share persisted one frozen question; the same Codex conversation listed and fetched it through `prism_questions`, then answered with the marker `PRISM_ANSWERED`. |
| Private draft | `UNSENT_PRIVATE_RESTART` persisted intact without creating another question; native document inspection did not return it. |
| UI restart | Closing only the UI and calling native inspection reopened a new owned pane; the same database, tabs and private draft remained. |
| CLI exit | Exiting the actual Codex TUI retired its binding; the existing Prism pane displayed disconnected state and retained revision 7. |
| Installed release resume | Exact resume restored revision 7/private drafts; a second live exact resume was rejected. A fresh fully typed Share survived CLI exit and was retrieved unchanged through native MCP after another exact resume. |
| Stable revision | The same model conversation called `prism_publish` with the existing document/node IDs and expected revision 6; revision 7 retained the omitted source and relationship. |

This loop used the launcher and the terminal UI, both removed in batch 7; it is
not reproducible as written.

The native probe also confirms installed-plugin MCP discovery and metadata,
private socket mode, actual server identity, and expected rejection of a fresh
unpersisted thread resume. See `docs/codex-integration.md` for the unresolved
native delivery gates. A passing fake-server lifecycle test does not certify
all Codex versions or bypass these gates.

## Real Claude loop

The check on 2026-11-09 used a temporary project (`/tmp/pl/project`, a short path
because of the Unix socket limit), a temporary isolated `CLAUDE_CONFIG_DIR`
holding a 0600 copy of the user's claude.ai login plus onboarding state, the
shipped `plugins/claude` package installed there through
`claude plugin marketplace add` and `claude plugin install prism@prism-local`
(not `--plugin-dir`), the release `prism --agent claude --project PATH --detach`
launcher inside a private tmux server, the ordinary interactive `claude` CLI
(2.1.319, Opus 5.5, auto permission mode by default in that fresh config), the
bridge and the real UI. The copied credentials were deleted afterwards. This
check consumes Claude usage.

| Check | Observed result |
| --- | --- |
| Launch and identity | `binding.json` recorded `agent: claude`, the pre-bound session UUID, `server_endpoint: claude-cli://%1` and the CLI pane PID; the pane ran `claude --session-id` with that UUID after the folder-trust prompt. |
| `/prism` from the installed mod | Opened Prism pane `%2` to the right (0 documents) without a model turn. |
| Publication and caller binding | The real model called `mcp__prism__publish` with three steps, one finding and three relationships; revision 1 appeared in the pane. No permission prompt was shown under auto mode; Prism has no approval channel and answered none. |
| Shared actions | UI acceptance, archive (cascading the finding's relationship) and undo advanced revisions 2, 3 and 4; the archived content was restored. |
| Stable revision | The model inspected and republished at expected revision 4 → revision 5, adding "Enforce size limit" and re-pointing an existing relationship while keeping every existing ID. |
| Stale selection | Sharing a draft selected at revision 4 after revision 5 was refused as STALE with the draft kept; reselect and `Ctrl-S` shared it. A retrieval requested before the Share correctly reported no shared questions. |
| Share retrieval | The same Claude session retrieved the frozen question through `mcp__prism__questions` and answered with the marker `PRISM_ANSWERED`. |
| `/clear` | The mod's `session.end` report retired the binding (generation 2) within seconds; the CLI pane stayed alive; the UI showed `Disconnected · Binding retired; explicitly resume` with revision 5 retained; `/prism` in the new session returned `prism --agent claude --resume <new session UUID>`. |
| Exit and exact resume | After `/exit`, `--resume <original UUID>` restored revision 5 and the shared question in a new binding and reopened a pane on `/prism`; a second live exact resume was rejected naming the existing pane. |
| Simultaneous sessions | A second `prism --agent claude` in the same project created a separate window, binding and empty workspace while the first stayed connected. |
| CLI exit | `/exit` in each pane retired its binding; Prism sent no signal to any Claude process. |

Interactive approval ownership in default (non-auto) permission mode and
busy-queue cancellation were not exercised; they gate only the disabled native
send modes, not Share. This loop used the launcher, the tmux pane and the
terminal UI, all removed in batch 7.

## On-demand tmux attachment (2026-11-09)

The native plugins now attach to an already-running CLI inside tmux. The first
Prism call verifies inherited tmux identity against Linux process ancestry,
creates the bridge, and opens the UI to the right without launching another CLI.
Attached bindings never authorize termination of the user's CLI or its pane.

The tmux version of `tests/attachment.py` verified lazy attachment, publication,
pane reuse/reopening, refusal of unrelated processes and conflicting
conversations, duplicate bridge ownership, outside-tmux instructions, and real
Claude `/prism` through its native process API. Its four tests passed without
model requests.

A separate isolated real Codex 0.167.0 TUI, started normally with the native Prism
plugin, called `prism_inspect` after its one-time tool approval. The call returned
`pane.id = "%1"`, the original pane remained `%0`, and the assistant confirmed
completion. No `prism --agent`, `--remote`, or replacement conversation was used.
The isolated tmux server and temporary Codex home were removed afterwards.

The attachment tracks Codex's MCP process lifetime, not app-server thread events;
it rejects a different live thread claiming the same pane. Claude session-end
hooks retire their attachment. Native Start/Steer/Queue remain disabled.

## Attachment without tmux (2026-11-10)

The binding identifies the attached CLI by process ID and start time: the
Claude CLI (the parent of `prism attach`) or the Codex MCP process. No tmux,
pane or launcher is involved; the desktop app shows the workspace.

Result: **143 Rust tests** across the workspace (bridge and `prism-core`),
formatting, Clippy with warnings denied and the release build passed;
`cargo tree -p prism` lists none of the removed terminal-UI dependencies.
`tests/attachment.rs` runs the real binary without model requests, and
`tests/attachment.py` passed its Claude test:

- Codex MCP (`attachment.rs`): the first tool call attaches lazily, records the
  MCP process and prunes retired runtimes whose lease is free; later calls reuse
  the binding; a second bridge for it is refused; a bridge killed without
  retiring its binding is restarted by the next call; another thread through the
  same MCP process is refused without retiring the binding; the binding retires
  when the MCP process exits.
- Claude `prism attach` (`attachment.rs`): a second session of the same Claude
  process retires the stale binding of the first, and the next attachment prunes
  its runtime once its bridge ended.
- Claude print mode (`attachment.py`, skipped without `claude` on PATH): `/prism` attaches, records the Claude process, reports the
  published documents and the app link (retrying, pairing file not found, in
  the test), and `session.end` retires the binding while the CLI keeps running.

The real loop against the desktop app (publish, ask, answer, drop, undo,
`/clear`, resume) needs the app running on the host and a Claude restart so the
changed mod loads; it was not run in this batch.

## Explain (2026-11-12)

Automated: `claude plugin test plugins/claude` runs `plugins/claude/tests/prism.test.ts`
against the engine's test kit, with the bridge faked behind `$.process.run`, `$.fs.read`
and `$.http.fetch` and the poll on a mocked clock: an ask fills the prompt box and reports
`prompt_filled`; an explain request is submitted once and reports `prompt_submitted` only
after the submission resolved, while later polls do not submit it again; a dropped or
rejected submission goes to the prompt box (`prompt_filled`) and the other pending
questions go on; a fill the box refuses is tried again at the next poll and never
submitted again. The bridge side (`queued` for a submitted, `submitted` for a filled
request, answers only for explain requests) is in `tests/applink.rs`, the app side in
`app/ui-tests` (`action-checks`, `split-checks`).

Manual, in the real run on the Mac (not done here; needs the new app, the new bridge
binary and a Claude restart):

- Explain on an idle conversation: the request is sent without Enter, the agent records
  the explanation, the item shows it with its `explained` badge.
- Explain while a turn runs: the request waits behind it ("Explaining…") and is answered
  after the turn.
- A submission the CLI refuses (for example under a dialog or a refusing hook) lands in the
  prompt box; the item says "In the CLI prompt box: press Enter there".
- `/clear` or exit before the answer: the item says "No explanation arrived; E asks again".
- A Codex tab: Explain is disabled with "Explain needs the Claude mod; ask in Codex instead".

## Bookmarks (2026-11-12)

Automated: the store side (item and selection bookmarks, revision checks, undo, survival of
publish, close, reopen and restart, the `bookmarks` column added to an older store and kept
by an older binary's write, undo records written before bookmarks) is in `tests/core.rs`;
the tools and `inspect` in `tests/bridge.rs`; the app link in `tests/applink.rs`; the wire
format (protocol 3) in `prism-core/tests/protocol.rs`; the app in `app/ui-tests`
(`bookmark-checks`; screenshots `bookmarked`, `bookmarks-list`, `diagram-bookmarked`).

Manual, in the real run on the Mac (not done here; needs the new app and the new bridge
binary, protocol 3 on both sides):

- `B` on an item, on selected text and on several items; the marks on card, box and pane.
- `Shift+B`, then a bookmark in another document, in the diagram and in split view.
- Ask the agent to "revise the bookmarked items": it reads them with `inspect`.
