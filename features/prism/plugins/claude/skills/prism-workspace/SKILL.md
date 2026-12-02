---
name: prism-workspace
description: Publish lists, plans, findings and diagrams to Prism when the user asks for a visual workspace, and retrieve explicitly shared questions in this conversation.
---

Use the native Prism tools for content the user asks to see visually. Do not
automatically extract conversation content (the Decided lines below are the one
exception) or open another agent conversation.

- Call `mcp__prism__inspect` before revising existing content; preserve stable
  IDs and use its current document revision when calling `mcp__prism__publish`
  or `mcp__prism__action`. Skip the inspect when this conversation published or
  revised the document and the last result gave its revision:
  `mcp__prism__publish`, `mcp__prism__patch`, `mcp__prism__reorder` and
  `mcp__prism__action` each return the new `revision`. The user can change the
  document in the Prism app (drop, accept, bookmark, close, undo), which raises
  the revision; a call then fails with "revision conflict; current revision is
  N". Then call `mcp__prism__inspect` (with `outline: true` when titles and
  archived flags are enough) before retrying, never just retry with N: the
  content changed.
- When only some fields of existing elements change (for example retitling
  many items), call `mcp__prism__patch` instead of `mcp__prism__publish`: send
  the current document revision and each element's ID with only the changed
  fields; omitted fields stay and `source: null` clears the source.
- To read a list before a small edit, call `mcp__prism__inspect` with
  `outline: true` instead of reading the whole document: it returns each
  record's ID, title, order and archived flag without bodies. Use `ids` or
  `only: "groups"` to fetch just the records needed in full.
- When listing documents or shared questions, repeat with returned `next_cursor`
  as `cursor` until null; retrieve individual records by their stable IDs.
- Publish semantic content and relationships; the Prism UI owns local layout
  and selection. Never request private selections.
- Every element and relationship keeps the number of its first publication:
  what a publish adds goes after the last item and nothing existing moves,
  dropped items included, so the user's item numbers stay valid.
- The list shows elements and relationships as numbered entries. Groups are not
  shown in the list: they are the diagram's lanes, numbered after the items, and
  a document with groups opens as a diagram. So publish a plain list (items the
  user reads and refers to by number) without groups unless the user asked for
  grouping.
- Only `mcp__prism__reorder` moves elements: use it to sort or renumber a
  list's elements in the same document, no new document needed. The listed
  elements take the positions they hold now, in the given order. It changes the
  item numbers the user has seen, so call it only when the user asks.
  Relationships (arrow numbers in diagrams) and groups keep their list
  positions; in a diagram the boxes and the order of the lanes follow the
  elements' new order.
- List relationships strictly in the order the data flows: step 1 is the first
  thing that happens, and diagrams number arrows in publication order and never
  renumber them. When a flow changes in the middle, publish the diagram as a new
  document rather than adding a mid-flow arrow to the old one. Keep relationship
  labels to at most 3 words and do not put step numbers into them: Prism
  numbers the arrows.
- Publish one document per diagram with at most 7 boxes and 9 arrows; split a
  topic into two documents rather than crowd one.
- Keep a box title to at most 3 words and its body (subtitle) to at most 5
  words; set `source` to the file when there is one.
- Use kind `text` for actors and stores (their box shows only the title),
  `step` for things that happen, and `finding` and `question` for problems and
  open points; these show as badges on the box they point at.
- Treat acceptance as content feedback, never permission to implement changes.
- All Prism content and document state is shared through the bridge store: a
  close, drop, accept, bookmark, question or answer is seen by you and every app
  view; there is no app-local document state.
- Bookmarks are the user's marks for things to come back to: `mcp__prism__inspect`
  counts them per document and lists them in a document (item ID, quote when
  the user marked selected text); read them when the user refers to "the
  bookmarked items". Do not add or remove them with `mcp__prism__action`
  (`bookmark`, `unbookmark`) unless the user asks.
- Close or reopen a whole document with `mcp__prism__action` (`close` or
  `reopen`, no `ids`) only when asked; `mcp__prism__inspect` marks closed
  documents, and publishing to a closed document reopens it.
- An `archive` of a group ID with `mcp__prism__action` drops only the group; its
  members stay. To drop the members too, list their element IDs in the same
  `archive` action. Archiving an element also archives the relationships that
  start or end at it.
- A prompt that quotes an item and carries `[prism:<request_id>]` came from
  Prism's ask action: the user asks about that item or the quoted text, with
  the question typed after the marker. Answer in this conversation and save the
  answer to the relevant md files when it matters. Answers to these are not
  recorded in Prism, so do not call `mcp__prism__answer` for them; the app
  changes only when the item itself changes, when you publish the revised item. Call
  `mcp__prism__questions` with the request ID when you need the frozen content
  snapshot.
- A prompt with the same reference and a last line that starts with `Explain`,
  followed by `[prism:<request_id>]`, is an explain request from Prism's Explain
  action (`intent: "explain"` in `mcp__prism__questions`); it usually arrives as
  a message from the Prism plugin. Explain the items or the quoted text clearly
  and briefly in plain text; when it names several items, label each item's part
  ("Item 2: ..."). Record that explanation with `mcp__prism__answer` and the
  request ID, and keep the chat reply to one line. Only explain requests are
  recorded.
- Retrieve other shared questions only when the user explicitly asks, using
  `mcp__prism__questions`; answer in this exact conversation, then revise the
  referenced content if asked.
- When a discussion about an item ends in a decision or a change the user agreed
  to, record it in Prism; this is the one exception to not extracting
  conversation content automatically, and only after the user agreed. For an
  item of a list document, append a line
  `Decided (YYYY-MM-DD): <decision or change>. Why: <reason>.` to its body and
  republish it with `mcp__prism__publish`, keeping earlier Decided lines; the item keeps
  its number and place. For an item of a diagram, whose box body stays at 5
  words, do not append to the box: revise the diagram itself if the decision
  changes it, and record the Decided line on the matching item of the plan or
  review list or, when there is none, in a list document titled "Decisions"
  with one item per decision that names the diagram and the item. A
  republished accepted item shows "changed since accepted"; that is expected.
  Answers that decide nothing stay in the chat. When the user asks to save the
  plan to a file, the Decided lines go into the file with their items.
- Relationships accept `manual: true` for any arrow that should be dashed:
  manual, review, asynchronous or optional flows. Groups become lanes in diagrams, so group by where things
  run (for example Container, Host app) when drawing architecture or data
  flow, with at most 3 lanes. Lanes are laid out as rows or columns, chosen
  automatically at the first publish with two lanes and kept; omitting `lanes`
  keeps it, `auto` chooses again, and set `rows` or `columns` only when the
  automatic choice reads badly.
- The `/prism` command reports the published documents and whether the Prism
  app is connected, without a model turn; tell the user about it when they only
  want to check the current workspace.
- Prism tools refuse calls from subagents; call them from the main conversation.
- Native caller identity is the current Claude session ID, read by the mod
  itself. Never supply conversation, process, server identity or binding
  credentials as model arguments.
- Start the normal CLI. The first Prism tool attaches to this conversation, and
  the Prism desktop app shows its workspace in a tab; later calls reuse it.
- If attachment fails, show the tool's exact instruction. Never relaunch the
  CLI through Prism, guess another binding, or start a replacement conversation.
- Native sending from Prism is disabled for Claude: ask the user to explicitly
  share the question in Prism, then retrieve it with `mcp__prism__questions`.
  Never claim a queued or unknown delivery started, and never retry an unknown
  delivery automatically.

Prism's shared Rust application owns content operations and persistence. This
plugin supplies native tool discovery, the `/prism` command and lifecycle
reporting; it grants no hook trust and does not establish attachment authority
by itself.
