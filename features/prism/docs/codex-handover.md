# Codex handover (desktop app)

Written 2026-11-10, updated 2026-11-13, for the Codex agent. The Claude side is done; these points are
Codex-only or need the Codex container.

## Changed for Codex in batches 3-7

- `src/mcp.rs`: the binding-path parameter is gone; every call attaches the MCP process
  (`ensure_attached`, keyed by process ID and start time). Another thread through the same
  MCP process is refused. Tool descriptions of `prism_publish`, `prism_inspect`,
  `prism_questions` updated.
- `src/main.rs`: `prism mcp` no longer reads `PRISM_BINDING_FILE`; the `prism --agent`
  launcher and its supervisor are deleted.
- `src/bridge.rs`: the observer of the launcher's private app-server and its tests are
  deleted; the health check no longer reports `native_connected`.
- `src/adapters/codex.rs`: `thread_closed()` and `retirement_reason()` removed (only the
  observer used them).
- `plugins/codex/.mcp.json`: `env_vars` is `["PRISM_APP_FILE", "PRISM_APP_HOST"]`
  (`tests/codex.rs` asserts it). Codex README, `SKILL.md` and `docs/codex-integration.md`
  carry dated sections.
- Retired runtime directories under `.prism/run` are pruned on attach.
- `tests/attachment.rs` covers the Codex MCP path with the real binary.

## Changed after batch 7 (2026-11-10 to 2026-11-13)

All of this is in the shared bridge and `prism-core`, so Codex gets it with the new
`prism` binary; the Codex-facing parts are the tool descriptions in `src/mcp.rs` and
`plugins/codex/skills/prism/SKILL.md`, both already updated.

- **Shared state only** (Decision 8 in `docs/app-plan.md`): every change to documents and
  content goes through the bridge store; the app keeps only presentation.
- **Close and reopen documents**: `prism_action` takes `{"action":"close"}` and
  `{"action":"reopen"}` without `ids` (unknown fields are refused). `prism_inspect` marks
  each document with `closed`. Publishing to a closed document reopens it. Store column
  `documents.closed`, schema version unchanged.
- **Numbers never change**: every element, relationship and group keeps the position of
  its first publish (`order` on all three); a publish never reorders, new records go to the
  end. Diagram arrows are numbered (steps) in that order, and Prism always numbers them
  itself, also when a label starts with a digit.
- **Dropped items stay**: an archived item stays in place, greyed with a "dropped" badge;
  ask, accept and drop refuse it; undo restores it.
- **Ask goes straight to the conversation**: the app sends the item reference and the
  quoted text without a typed question (`prism-core/src/ask.rs`); the user types the
  question in the CLI.
- **Answers are not recorded**: answers to ordinary asks stay in the conversation and go to
  md files when relevant; Prism changes only when the agent publishes the revised item.
  Only explain requests (`intent: "explain"`, text ending with the line `Explain`) are
  recorded with `prism_answer`, which the bridge refuses for any other question.
- **Diagram rules for agents** (skill and `prism_publish` description): at most 7 boxes,
  9 arrows and 3 lanes per document; relationships listed in data-flow order; labels of at
  most 3 words without numbers; kind `text` for actors and stores (their box shows only
  number and title); a changed flow is published as a new document.
- **Lanes as rows or columns**: `prism_publish` takes an optional `lanes`
  (`"rows"`, `"columns"`, `"auto"`, or omitted/`null` to keep the stored value). The bridge
  stores the automatic choice at the first publish with two lanes, so a diagram does not
  flip between revisions.
- **Dashed arrows**: `manual: true` on a relationship draws it dashed, for manual, review,
  asynchronous or optional flows.
- **Explain**: a shared question can carry `intent: "explain"` (its text ends with a line
  starting with `Explain`) and `quoted` (the item whose text selection is quoted).
  `prism_questions` reports both. The agent explains the item, records it with
  `prism_answer` and keeps the chat reply to one line; for several items it labels each
  part ("Item 2: …"). In the app Explain is disabled on Codex tabs until point 7 is solved.
- **Bookmarks**: the user's marks for things to come back to, shared records of a document
  (`Bookmark {id, item, quote?, order}`, store column `documents.bookmarks`).
  `prism_action` takes `{"action":"bookmark","ids":[…]}` and
  `{"action":"unbookmark","ids":[…]}` (whole items only from the tool; a bookmark change
  makes a new revision like accept). `prism_inspect` lists a bookmark count per document
  and the bookmarks of one document. Read them when the user refers to "the bookmarked
  items"; do not add or remove them unless asked.
- **Decisions on items** (skill rule): after the user agreed to a decision or change, append
  `Decided (YYYY-MM-DD): <decision or change>. Why: <reason>.` to the list item's body and
  republish it; for a diagram item, record it on the matching list item or in a list
  document titled "Decisions".
- **Records remember their first publish**: optional `created_revision` on elements,
  relationships and groups; the app shows "new" or "changed" from it.
- **App protocol is 3** (2 added close/reopen, 3 added bookmarks): an older `prism` binary
  and the current app refuse each other with a message naming both numbers. Install the
  current binary in the Codex container.
- **App**: diagram zoom is continuous with an explicit detail level, boxes look like the
  list cards, arrows show step numbers, two documents can be shown side by side, the side
  pane is resizable, the app remembers ended and last-seen sessions across its restarts.
  Nothing Codex-specific.

## Codex checklist

1. **Closed (2026-11-13):** deleted the unused `src/adapters/codex.rs` and its module
   declaration. Moved `connect_unix` unchanged into `src/io.rs`, retained its full-listener
   regression there, and updated the two bridge references. Dependencies remain needed.
2. **Closed (2026-11-13):** removed unused `AgentKind::label()` from
   `prism-core/src/model.rs`; the used `cli_name()` remains.
3. **Closed (2026-11-13):** `prism_status` exposes the bridge's read-only `status`
   operation through the existing native attachment. Ask "Prism status" or invoke the
   Prism skill without a content/retrieval request; it reports link state and errors.
4. **Closed (2026-11-13):** the native no-model probe verified exact forwarding of fresh
   `PRISM_APP_FILE` and `PRISM_APP_HOST` values into the installed plugin's MCP process,
   using `env_vars` read from `plugins/codex/.mcp.json`; both configured-thread MCP
   processes passed too. See `docs/validation.md`.
5. **Closed (2026-11-13):** Gate 1.3, Codex half: `~/.codex/prism/app.json` is readable
   through the host's mounted Codex directory with mode 0600. The live app at
   `host.docker.internal:7717` proved the same token with protocol 3; no token was printed.
6. **Closed (2026-11-13):** the real native Codex/host-app loop passed publish, Ask without
   typed text, drop, undo, close, reopen and bookmark. Native inspection verified revisions
   1, 2, 3, 4 and 6 and the preserved Ask snapshot; see `docs/validation.md`.
7. **Closed (2026-11-13):** Ask and Explain show a selectable prompt with the exact shared
   request ID; the user sends it in the publishing Codex conversation. The skill retrieves
   its frozen snapshot and waits for the user's actual question on a reference-only Ask.
   Explain is enabled on Codex tabs and waits for this explicit handoff, without claiming
   automatic prompt insertion. Claude's mod delivery is unchanged.
8. Restart Codex after installing the new binary so it loads the new tool schema
   (`prism_status`, `prism_action` close/reopen/bookmark/unbookmark, `prism_publish` `lanes`) and skill
   text. The release binary was built and installed to `~/.local/bin/prism` on
   2026-11-13. `codex plugin add prism@prism-local --json` refreshed the stale cached
   plugin; its `.mcp.json` and skill now match the repository. After the status addition,
   the final binary and skill were installed again; a fresh `tools/list` shows all six
   tools. The user confirmed the current conversation has not restarted; restart is
   still pending.
9. **Closed (2026-11-13):** the user clicked Explain in the host app and sent its exact-ID
   prompt here. Codex retrieved the request, recorded the explanation with `prism_answer`,
   and the user confirmed it appeared in the app. See `docs/validation.md`.
