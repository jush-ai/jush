# @jush-agent/web-components

`<jush-transcript>`, the transcript of a Jush agent as a custom element, for
your page in any framework, or none: messages and answers as they stream,
commands with their output, changes to files, subagents, images and widgets,
drawn as Jush's web app draws them.

It draws what you give it and asks no server for anything. Your server passes
on the events of a conversation it runs with
[`@jush-agent/sdk`](../sdk/README.md), and your page hands each to the
element:

```ts
const conversation = core.conversations.open(chat.conversation)
for await (const event of conversation.events()) {
  stream.send(JSON.stringify(event)) // your stream, after your sign-in
}
```

```html
<link rel="stylesheet" href="/assets/jush-web-components.css" />
<script type="module" src="/assets/jush-web-components.js"></script>
<style>
  jush-transcript { height: 100vh; }
</style>
<jush-transcript></jush-transcript>
<script type="module">
  await customElements.whenDefined('jush-transcript')
  const view = document.querySelector('jush-transcript')
  new EventSource('/chats/42/events').onmessage = (message) => view.show(JSON.parse(message.data))
</script>
```

With a bundler, import `@jush-agent/web-components` and
`@jush-agent/web-components/style.css` instead. The page's scripts and styles
load more files beside them as a transcript needs them, so serve the whole
`dist/`.

## What the element takes

| Member | What it does |
| --- | --- |
| `show(event)` | Shows one of the events of `conversation.events()`, in their order |
| `history` | Reads what the events left out: `transcript(node, page)` an older page, as the reader scrolls up, and `block(node, id)` a long block whole |
| `fileUrl(sha256, mediaType)` | Where the browser loads a file of a message from |
| `widgetUrl(id)` | Where the browser loads the document of a widget from |
| `agent` event | The reader chose a subagent, whose id is `event.detail.node` |

Each function calls a route of your server, which answers with the SDK:

```ts
view.history = {
  transcript: (node, page) => postJson('/chats/42/transcript', { node, page }), // conversation.history.transcript(node, page)
  block: (node, id) => postJson('/chats/42/block', { node, id }), // conversation.history.block(node, id)
}
view.fileUrl = (sha256, mediaType) => `/chats/42/files/${sha256}?type=${encodeURIComponent(mediaType)}` // core.blob(sha256)
view.widgetUrl = (id) => `/chats/42/widgets/${id}` // widget.of(conversation).document(id)
view.addEventListener('agent', (event) => openAgent(event.detail.node)) // subagents.of(conversation).events(node)
```

- Every one is optional. Without `history` the transcript starts where the
  events do. Without `fileUrl` a message's files show as their names, and an
  attachment or, without `widgetUrl`, a widget in a reply as the line that
  names it.
- Answer a file with the media type it is asked for, and with
  `Content-Security-Policy: sandbox`: an SVG or an HTML file a user sent then
  runs no script as your site.
- After a lost connection, start `events()` again and show its events to the
  same element: it goes on where it was. The events of another agent take the
  place of the one shown.
- With the `subagents` plugin, the events include the targets of agent links.
  To show a chosen member, use `subagents.of(conversation).events(node)` and
  `await subagents.of(conversation).history(node)` on your server.
- A page holds as many elements as it likes, such as one for each agent.

## How it looks

- The element fills the height you give it and scrolls inside it.
- It is light or dark as `data-theme` of the page's `<html>` says, `light` or
  `dark`. Without it, the element sets it as the reader's system is.
- It speaks the page's `lang` when Jush does, and otherwise the reader's
  language.
- It renders in the page's own tree, without a shadow root, and its
  stylesheet also resets the styles of the page's own elements, as Tailwind
  CSS does.
- It is read-only. Your page has its own controls, which your server answers
  with `send`, `steer` or `abort`.

Part of [Jush](../../README.md). The package is under the Apache License 2.0.
