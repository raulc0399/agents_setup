# Prism for Codex

Install the built `prism` binary on `PATH`, then register this directory using
the installed Codex CLI:

```sh
codex plugin marketplace add /absolute/path/to/features/prism/plugins/codex
codex plugin add prism@prism-local
```

Start `codex` normally and discuss your task. When needed, ask it to show the
plan in Prism. The first tool call attaches that same conversation, and the Prism
desktop app shows it in a tab; later calls reuse the attachment. No CLI restart
is needed for attachment. After installing an updated binary or plugin, restart
Codex to load its current tool schema and skill.

Ask "Prism status", or invoke the Prism skill without a publication or retrieval
request, to report the app link state through `prism_status`. It returns the
host, port, pairing-file availability and any connection error without changing
content. Only `connected` means the link is established; the first call can
still report `connecting` or `waiting`.

The native compatibility manifest loads `skills/prism/SKILL.md` and `.mcp.json`.
The binding records the MCP process by its process ID and start time. Native
`_meta.threadId` identifies the conversation. The MCP process owns the connection
lifetime, not the user's CLI. No hooks are required.

Native question sending stays disabled until current-conversation lifecycle and
all required approval ownership gates pass. Explicit sharing and retrieval from
the same conversation remain available through the shared application.

In Prism, Ask and Explain share the selected items and show a selectable prompt
in the item panel. Send it in the Codex conversation that published the item:
Ask retrieves the reference for your next question; Explain retrieves the
request and records the explanation back in Prism. The prompt names the exact
request, so several shared requests cannot be confused. You can also say that
you asked or clicked Explain in Prism; Codex retrieves the request or asks which
one when ambiguous. These actions do not wake Codex automatically or fill its
prompt box.

Remove only the native package with `codex plugin remove prism@prism-local`.
Project `.prism/state.db` content is preserved.
