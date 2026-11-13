# Prism for Codex

Start the Prism app on the host (`cargo tauri dev` in
`features/prism/app/src-tauri`). Mount the host's `~/.codex` at the container's
`~/.codex`, so the app's `prism/app.json` is readable there. The default app host
is `host.docker.internal`; plain Linux Docker also needs
`--add-host=host.docker.internal:host-gateway` and a reachable app listener.

In a fresh container, install the build tools from
[development-setup.md](../../docs/development-setup.md), then run from the
repository root before starting Codex:

```sh
cd features/prism
cargo build --locked --release
install -D -m 755 target/release/prism "$HOME/.local/bin/prism"
export PATH="$HOME/.local/bin:$PATH"
codex plugin marketplace add "$PWD/plugins/codex"
codex plugin add prism@prism-local
codex
```

When recreating this container with the same project and Codex-home mounts, the
plugin remains installed but `~/.local/bin/prism` is lost. If the current release
binary remains in `features/prism/target/release` and matches the container's
architecture, repeat only the `install` and `export` commands above before
starting Codex. Put those commands in the container startup sequence to restore
the binary on every creation; otherwise rebuild it first.

Start `codex` normally and discuss your task. When needed, ask it to show the
plan in Prism. The first tool call attaches that same conversation, and the Prism
desktop app shows it in a tab; later calls reuse the attachment. No CLI restart
is needed for attachment. If Codex already started without the binary, restore
it, open `/plugins`, disable Prism, wait for completion, then enable it again.
This reload recovered the failed MCP connection in the existing conversation on
Codex 0.169.0. After updating the plugin, use the same reload to load its current
tool schema and skill, then ask "Prism status" to verify the connection.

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
