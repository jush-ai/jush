---
status: proposed
---

# A program builds its own pages, from the core's data and events

Supersedes:

- 0302 (A program's page shows a conversation with the web app's own views)
- 0368 (A program's page shows one conversation, through the program's own
  address)

This is the record for 0443's eleventh package, *Pages*.

## Problem

A program shows a conversation on its own page with `<jush-conversation>`, the
whole view of Jush's web app: the transcript, the composer, the windows. The
page speaks the web app's own protocol, so the core has to answer it, and has to
hold the page back from everything the program did not allow:

```ts
const page = core.conversations.open(chat.conversation).page({
  base: '/chats/42/jush',
  allow: [],
})
```

The product's page thereby reaches into the core, and the core's callers into
the product:

- The core has a list of the 65 requests the web app makes and what each
  needs, the 20 names of `allow`, and a filter over everything it tells a page
  (`crates/core-api/src/page.rs`). A new request of the web app is missing on a
  program's page until somebody adds it there.
- The web app asks in 22 places whether it runs on a program's page, and in 30
  whether it may show a control. A change to the web app has to work on both.
- A program that wants one part has the whole: a console that only shows what an
  agent did loads the composer, the windows and their connection, and turns
  each off.

0443 decided that the core serves no page. This record says what a program has
in its place.

## Decision

A user of the web app sees no change.

The core gives a program data and events, and the program's own server gives
its page what it chooses. `@jush-agent/web-components` draws a transcript from
that data, and asks no server for anything.

```text
browser                          the program's server          the core
<jush-transcript>                its sign-in, its chats
  view.show(event)  <----------- its stream <----------------- events()
  view.history.transcript() ---> its route  -----------------> history
```

The program's server, for a console that shows a chat's agent at work:

```ts
const conversation = core.conversations.open(chat.conversation)
for await (const event of conversation.events()) {
  stream.send(JSON.stringify(event))
}
```

Its page:

```html
<link rel="stylesheet" href="/assets/jush-web-components.css" />
<script type="module" src="/assets/jush-web-components.js"></script>
<jush-transcript></jush-transcript>
<script type="module">
  const view = document.querySelector('jush-transcript')
  new EventSource('/chats/42/events').onmessage = (message) => view.show(JSON.parse(message.data))
</script>
```

What that page shows, as the agent works:

```text
                                         +---------------------------+
                                         | Draft the notes for this  |
                                         | week                      |
                                         +---------------------------+
  First I list the notes, one line at a time.
  > Ran 2 commands for 2s
  There are three files.
  * Agent finished: Count files
```

### What a program can do on its page

| To show or do | The program uses |
| --- | --- |
| The transcript, as it streams | `events()`, and `<jush-transcript>` or its own view |
| Older parts, and a long block whole | `history.transcript`, `history.block` |
| What a running command writes | the `shell_output` events |
| A subagent's transcript | `events(node)` |
| An image or another file of a message | `core.blob` |
| A chart or a small page in a reply | `widget.of(conversation).document(id)` |
| A composer, Stop, a model menu | its own controls, with `send`, `abort`, `update` |
| Files and changes | its own views, with `files` and `changes.of(conversation)` |

A program's page loses the web app's composer and its windows, the browser's
live view among them. A program that wants one builds it.

### The SDK

- `conversation.page()`, `ConversationPage`, `PageOptions` and `PageOperation`
  are gone.
- `events()` starts with what the conversation holds: its agents, and the latest
  page of its transcript. Today a loop that starts once the conversation is open
  hears only what changes later, so a second viewer misses what the first one
  saw.
- `events(node)` follows the subagent `node` in the same way: its transcript and
  its commands' output, with every agent's entry. Today a program reads a
  subagent's transcript, and hears nothing as it grows.
- A conversation that cannot run, since its provider was removed or no model is
  chosen, tells what it holds and why, and goes on once a message opens it.
  Today its loop throws, though the history is there to read.
- Every event is plain JSON, so a server passes it on without reading it:
  `disconnected`, which held an `Error`, holds its `message`.
- `widget.of(conversation).document(id)` answers a widget's page as a whole
  `Response`, which loads nothing from Jush and whose headers keep its scripts
  apart from the program's page. Widgets are numbered across a core, so
  another conversation's `w2` is easy to guess: only the conversation's own are
  answered, and any other is a page with the status 404.
- `fileBrowser` leaves `@jush-agent/sdk/plugins`: it was the Files window, and
  did nothing else.

```ts
class Conversation {
  /** What the agent holds now, then each change of it: the main agent, or the subagent `node`. */
  events(node?: string): AsyncGenerator<ConversationEvent>
}
```

### The element

```ts
interface JushTranscript extends HTMLElement {
  /** Shows one of the events of `conversation.events()`, in their order. */
  show(event: ConversationEvent): void
  /** Reads what the events left out: absent, the view offers no older part. */
  history?: Pick<ConversationHistory, 'transcript' | 'block'>
  /** Where the browser loads a file of a message from, by its SHA-256, and the type it is shown as. */
  fileUrl?: (sha256: string, mediaType: string) => string
  /** Where the browser loads the document of a widget from. */
  widgetUrl?: (id: string) => string
}
```

- It is read-only and holds no connection. What the program does not give, it
  shows as text, such as an image's name.
- A page holds as many as it likes, such as one for each agent.
- It takes the events of a loop that starts again, as after a lost connection,
  and stays where the reader is.
- It is light or dark as the page's `<html data-theme>` says, or as the reader's
  system is, and speaks the page's `lang` when Jush does.
- A click on a subagent is an `agent` event with its `node`. The program shows
  that agent's transcript, or does nothing.
- It is built from `web-ui`, the views that take everything as properties, as
  the page of a shared conversation is. The web app is no longer built twice.

### What goes

- In the core's process: `page.rs`, the routes below
  `/cores/{core}/pages/{conversation}`, and the caller bound to a page.
- In the web app: `elements/`, `program-page.ts`, `page-operations.ts`, and the
  52 places that ask either.
- Among the plugins a program can add: `file-browser`, which is the server's
  alone now.
- No data changes. A program that calls `page()` stops compiling, and a
  `<jush-conversation>` of an earlier release cannot reach a new core. The two
  packages are released together, under one version.

## Spike

- **A program with the SDK alone**, against a scripted model: the main agent's
  text as it streamed (35 patches), a running command's lines, the queue and the
  agents' phases all arrived. A subagent's transcript could be read, and brought
  no event. That is the gap `events(node)` closes.
- **An element that takes the events as JSON**: 40 lines around `web-ui`'s
  message list drew the same conversation, streaming included, from a stream of
  the program's own server. By its code, the list takes four more things from
  outside: older pages, whole blocks, and the addresses of files and of widgets.
  They are the element's properties above.

## Prior art

- [AI Elements](https://github.com/vercel/ai-elements) are components drawn from
  messages the page holds. The program's own route streams them, and the
  library knows no server.
- [assistant-ui](https://github.com/assistant-ui/assistant-ui) has an adapter
  for a store the program owns, `external-store-adapter.ts`: the program gives
  the messages and handles what the user does.
- [ChatKit](https://github.com/openai/chatkit-python) goes the other way, as
  0368 did: its element speaks its own protocol, which the program's server
  passes to a `ChatKitServer`.

Jush leaves the third for the first.

## Alternatives

- **No element at all.** The package `web-components` would go too. Each program
  would then draw Markdown, commands, diffs and subagents itself, which is most
  of what a console shows. The element costs the core nothing, since it takes
  only what any program can read.
- **Keep `<jush-conversation>` as an optional package**, as the built-in plugins
  became, with the filter in the program's process. It would keep the composer
  and the windows, and with them the web app's protocol as an interface of the
  core, the filter's 640 lines in another language, and the 52 places in the web
  app.
- **Give `<jush-transcript>` an address to read from**, as `src` was. The
  program's server would have to answer paths the element chose. With events and
  functions, it names its own.

## Open questions

None.
