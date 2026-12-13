---
status: accepted, superseded in part by 0409
---

# A Markdown document draws its widgets

## Problem

Alex asks an agent for a quarterly report and gets `reports/q3.md`. In a
reply, the agent can show the weekly orders as a widget: a chart Alex can
hover, copy as an image, and comment on. In the report, it can only describe
the chart or attach a static picture. The preview escapes HTML outside a
GitHub-like allowlist, so a page or a frame in the file shows as nothing.
Alex can comment on the report's sentences, but not on a figure in a chart.

## Decision

A fenced code block whose info string is `jush-widget` holds one whole widget
page, the same HTML that `jush widget create` takes. Wherever Jush previews a
Markdown document, it draws the block in place as a reply draws a widget:

````md
Orders rose in each week of the quarter.

```jush-widget
<!doctype html>
<title>Weekly orders</title>
<meta name="jush-frame" content="height: 320px">
<canvas id="orders"></canvas>
<script>...</script>
```
````

```text
  Orders rose in each week of the quarter.

  +--------------------------------------------------------------+
  | Weekly orders                                           [=]  |
  |                                                              |
  |   Total orders: 12,480                                       |
  |   [chart]                                                    |
  +--------------------------------------------------------------+
  +--------------------------------------------------------------+
  | Is 12,480 net of refunds?                                    |
  +--------------------------------------------------------------+
```

- It has a reply widget's card, title row, Copy as Image, size from
  `jush-frame`, appearance, and sandbox. A document block has no Share.
- Files, an attachment's preview, and each side of Changes draw it.
  GitHub, editors, and Jush's source view show the block as code.
- Only `jush-widget` runs. An `html` block stays a code sample.
- It shows at once. Its scripts run in an opaque origin with `HTML_SANDBOX`,
  as in an HTML file's preview and a reply's widget. They can reach the
  network, but nothing of Jush's.
- Words in it take comments as a reply's widget's do: the same field, marks,
  boxes under the card, draft, and message. Changes takes no comments.
- A document shows once the frames of its blocks are known, with a spinner
  after 300 ms. Nothing moves when a frame loads. A document without such
  blocks shows at once, as it does today.
- When the agent changes the document, a block that keeps its source and its
  number keeps its loaded page, as a reply's settled widget does.
- A block that the plugin cannot draw shows as its code: a page that is not
  HTML, a `jush-frame` that does not read, a plugin that is off, a source over
  the request's size limit, or a share's page. Turning the plugin on draws
  it.
- The agent learns the block from the widget guide, in one sentence:
  in a Markdown file, the same page goes in a `jush-widget` block.

### A source block

A fenced block `jush-<tag>` is a source block of the page block `<tag>`, for a
plugin whose manifest says that the block takes a source. The widget plugin
is the only one that does. Its source is the block's text.

```rust
// crates/plugin-interface
pub struct ReplyBlock {
    pub tag: String,
    pub facts: Schema,
    pub document: bool,
    /// A document's fenced block `jush-<tag>` draws it from its text.
    pub source: bool,
}

pub enum Request {
    // ...
    SourceBlock { user: UserId, tag: String, source: String },
}

pub enum Reply {
    // ...
    /// None for a source the plugin cannot draw, such as a widget page
    /// whose `jush-frame` does not read.
    SourceBlock { block: Option<SourceBlock> },
}

pub struct SourceBlock {
    pub facts: Value,
    pub document: String,
}
```

The backend serves the documents:

- `POST /api/source-blocks { plugin, tag, source }` answers
  `{ sourceBlock: { id, facts } | null }`. The ID is the source's SHA-256.
  The page sends one request for each block, all at once, so that a block
  needs only the JSON body's limit, not a share of it. The backend asks the
  plugin once per source. It holds each document by user, plugin, tag, and
  ID.
- `GET /api/plugins/:plugin/sources/:tag/:id` serves the held document as a
  sandboxed page, with a reply block document's headers. It answers 404 for
  a document the user does not hold.
- Neither route answers for a plugin the user has turned off, even for a
  document it holds: the `POST` answers `null`, and the `GET` answers 404.

A held document lives in the backend's memory for a day after its last
request. During that time, an open preview can redraw its blocks for a new
appearance. After that, memory is not kept for a source that no preview shows.
The backend holds at most 32 MiB of documents for each user and lets go of
the ones named longest ago first, since a request can bring a source of up to
the body limit and nothing else bounds how many arrive in a day. A restart
drops them all. A frame whose document is gone loads the page that says so
(`{ replyBlock: "unavailable" }`). The preview then asks for that block
again and mounts it anew. It does this once for each block until the
document changes, so a document that the backend cannot serve leaves its
block saying so rather than asking without end.

The page draws a source block with the block's component, as a reply does:

```ts
interface PageHost {
  // ...
  sourceBlock(plugin: string, tag: string, source: string): Promise<DrawnSourceBlock | null>
  sourceDocument(plugin: string, tag: string, id: string): string
}
```

In a document, the block's scope answers `blockDocument(tag, id)` with
`sourceDocument`. The component gets the source's ID as `id`, its facts,
`number`, its place among the document's blocks of its tag, comments where
the document takes them, and no `share`. `WidgetBlock` names an untitled
widget by `number`, *Widget 2*, where a reply's is named by its ID's number.
`WidgetFrame` does not change.

### Comments

```rust
pub enum CommentOn {
    // ...
    File {
        device: DeviceId,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<DocumentBlock>,
    },
    Attachment {
        id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<DocumentBlock>,
    },
}

/// A source block of a document: its tag, its number among the document's
/// blocks of that tag from 1, and its title.
pub struct DocumentBlock {
    pub tag: String,
    pub number: u32,
    pub title: String,
}
```

`start`, `end`, and `at` count in the block's rendered text, as for a
reply's widget. The model reads a run of such comments after a line that
names the block, such as
``The `jush-widget` block 2, `Weekly orders`, of `device:<id>/Users/alex/reports/q3.md`:``.
A comment whose block no longer holds its quote shows no mark, as a document
comment whose words are gone. A block is known by its number, so the agent
can rewrite a commented widget and its comments stay with it. A widget
inserted above a commented one takes that number, and the comments' boxes
stand under it.

Stored comments without `block` read as before, so no migration is needed.
An older page meets a newer backend only until it reloads, which the
release's version check asks for.

The gallery shows a document with a `jush-widget` block. Its server answers
the document route from the widget guide's pages, as it answers a reply's
widgets.

## Spike

None. Reading the code showed that the frame, its bootstrap, and its comment
bridge already serve any document the route answers. Only the source of the
document is new.

## Prior art

- GitLab draws a `mermaid` block in a frame sandboxed with `allow-scripts`.
  The frame loads a fixed renderer from GitLab's own route and receives the
  source by `postMessage`
  ([`render_sandboxed_mermaid.js`](https://gitlab.com/gitlab-org/gitlab/-/blob/master/app/assets/javascripts/behaviors/markdown/render_sandboxed_mermaid.js)).
  GitHub draws `mermaid`, `geojson`, and `stl` blocks in frames too. Jush
  follows the named fence. Its source is a whole page, not data for a fixed
  renderer, so the backend serves the page itself.
- Open WebUI draws HTML from a chat in a frame's `srcdoc`, with scripts on by
  default
  ([`Artifacts.svelte`](https://github.com/open-webui/open-webui/blob/main/src/lib/components/chat/Artifacts.svelte)).
  Jush serves a document of its own instead. A `srcdoc` inherits the policy
  of the page around it, and a share's page allows no inline script.
- VS Code's Markdown preview disables scripts until the user changes its
  security level
  ([`security.ts`](https://github.com/microsoft/vscode/blob/main/extensions/markdown-language-features/src/preview/security.ts)).
  Jush runs only a block that names Jush, in an opaque origin, as its HTML
  file preview does, and shows it at once.

## Alternatives

- **Name a reply's widget, `<widget id="w1" />`.** The file would not be
  whole. In another conversation, for another user, or on GitHub, `w1` shows
  nothing.
- **Reference a separate HTML file.** Two files must move together, and
  GitHub shows a broken link. Files already previews an HTML file.
- **Draw `html` blocks.** A README's HTML samples would run.
- **Allow `<iframe>` in the document's HTML.** It needs an address for the
  page, and GitHub removes it.
- **Post the source into a fixed frame, as GitLab does.** The frame would
  need a second copy of the bootstrap's placement and of `jush-frame`'s
  reading.
- **Ask before running.** Each document would need a click. The block is
  named for Jush and runs in the same sandbox as an HTML file's preview.

## Open questions

None.
