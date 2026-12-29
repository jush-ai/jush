# The `bun browse` tool

A product check uses the running product, or the gallery, the way a person
would, and shows the result in screenshots ([AGENTS.md](../../AGENTS.md)). This
document owns the tool that agents use for it: `bun browse`. It runs a
JavaScript check against a browser that stays open, over
[Playwright](https://playwright.dev), in the private package `packages/browse`.

For example, an agent in slot 2 checks that Reload shows the loading state at
once on a far backend, in one call:

```text
$ bun browse <<'JS'
await jush.up('web')
await jush.net.latency(400)
await page.goto('/chat/c-1')
const reload = page.getByRole('button', { name: 'Reload' })
await jush.timeline(() => reload.click(), [0, 100, 1500])
await expect(page.getByRole('button', { name: 'Stop' })).toBeVisible()
JS
Backend   http://127.0.0.1:3320  ready in 71 s
Web       http://127.0.0.1:3323  signed in as developer@example.test
timeline  /…/jush-slots/2/.cache/browse/shots/timeline-0ms.png     painted at -30 ms
timeline  /…/jush-slots/2/.cache/browse/shots/timeline-100ms.png   painted at 85 ms
timeline  /…/jush-slots/2/.cache/browse/shots/timeline-1500ms.png  painted at 1484 ms
Page      http://127.0.0.1:3323/chat/c-1 · "Reload check — Jush"
Focus     button "Stop"
```

## Why this project has its own tool, and why JavaScript

Before the tool, every check started from nothing. In 39 checks, agents wrote
at least 14 browser drivers and about 200 one-off scripts. They lost the most
time to the following problems:

- Getting the product into the state a check needs
- Fixed sleeps
- Elements they could not find
- The app's shared browser pane being hidden or shared
- Servers they could not stop cleanly

One agent's `pkill` stopped the user's own backend.

A first version of the tool gave each step its own command. A batch of fixes
then cost hundreds of model turns, one shell call per click, wait and look.

So a check is a short script, as the leading harnesses do it: Codex gives the
model one JavaScript REPL against a browser tab, and OpenAI's computer-use
guidance prefers such code to lists of actions.

The model already knows Playwright's API from its training, so the tool invents
no language of its own. Finding, acting and waiting are Playwright's. The tool
adds only what this project needs and Playwright does not have, on one object,
`jush`.

## A call

`bun browse` reads a script from standard input, or from a file it names, and
runs it as the body of an async function in which the following names are
defined:

| Name | What it is |
| --- | --- |
| `page` | The slot's browser page, a Playwright `Page`, open between calls. `page.goto` takes an address relative to the slot's web app. Actions wait at most 10 seconds for what they need, navigations 30, so a wrong locator fails quickly |
| `context` | Its `BrowserContext` |
| `expect` | Playwright's `expect`, whose assertions wait until they hold |
| `cdp` | A DevTools protocol session on the page |
| `jush` | The project's helpers ([What `jush` adds](#what-jush-adds)) |
| `keep` | An object that keeps its properties from one call to the next, for values a later call needs |

A call ends by printing what the script printed with `console.log` and the
screenshots it wrote. Then it prints the page's state, so the agent rarely
needs another call only to see where the page stands:

- Its address and title
- A dialog or layer that covers it
- The focused element
- The console errors and failed requests since the call began, without the
  requests that the page itself abandoned

A call has a time limit, ten minutes unless `--limit` says otherwise.

**Failures.** A script that throws stops there. The call prints the
following, in this order:

- The line of the script it stopped at
- What it was doing
- What Playwright looked for and found (its strict mode lists every element a
  locator matched, and an action on an element that something covers names
  what covers it)
- A screenshot
- The page's state

A step's failure is never silent and never a raw stack of the tool's own
frames.

**Waiting.** Playwright's actions and `expect` wait for what they need, so a
script never sleeps for a fixed time. `jush.turn()` waits until the open
conversation no longer runs, its subagents and background jobs included.

## What `jush` adds

`jush` is the object that holds the project's helpers. The following sections
describe them by purpose.

### The slot's servers

`jush.up(...servers)` starts `backend`, `web` and `gallery`, the first two when
none is named, on the slot's ports (slot *n*: backend 33*n*0, web 33*n*1,
gallery 33*n*2; the tool's own network listens on 33*n*3 and its scripted
model on 33*n*4). It waits until each answers, and signs the browser in with the
development account, keeping the page it shows when the backend still knows its
session.

`jush.down(...servers)` stops exactly the process groups it recorded, never
anything found by name, so the user's servers and other slots' are never
touched. `jush.down({ wipe: true })` also removes the backend's data and the
paired runner.

- **The backend's data.** It lives in the slot's `.cache/browse/`, through
  `bun xtask dev --data`, so a check can restart the backend as an upgrade does
  and see the page come back to the same account and conversations.
- **Passkeys.** `jush.up(..., { publicHost: 'localhost' })` gives the backend a
  public URL on `localhost`, the one name besides a real domain for which
  browsers make passkeys, so a check can add and use passkeys with Chrome's
  virtual authenticator through the page's CDP session.
- **Updates.** `jush.up('backend', { offerUpdates: '/tmp/updates' })`
  makes the backend offer Settings › Updates, as a server's does. Update
  Now writes its request to `version` in that directory, and a check tells what
  `jush-server` would, a line on the backend's management socket, `manage.sock`
  there.
- **A production build.** `jush.up('web', { built: true })` serves a production
  `vite build` of the web app instead of the development server, for a check of
  what only a build has, such as the service worker and opening offline.
- **Offline.** `jush.net.offline()` cuts the network of the Chromium context
  only, not that of a `jush.webkit()` page.
- **The `.env`.** `up` copies the user's `.env` into the slot for the backend,
  and `down` deletes it.
  - The `.env` can name the developer's Codex CLI sign-in
    (`JUSH_DEV_CODEX_AUTH`), which each start of the backend in the slot seals
    in a Codex entry, so a check sends its message to a real model the
    developer already pays for, and the slot's data needs no wipe for a newer
    sign-in.
  - The `.env` names the development model with the file types it reads
    (`JUSH_DEV_PROVIDER_ACCEPTED_EXTENSIONS`), so a check that shows the model
    an image sees it attached. A model whose types are left unknown is shown no
    file, and a check would then report a refusal that says nothing about the
    change it checks.

### Screenshots, timelines and colors

The following helpers show the page:

- `jush.shot(name, { element, region, zoom, page })` writes a PNG of the slot's
  page, of `page` such as one of `jush.webkit()`, or of the page `element` is
  on (`zoom` only on the slot's page). The PNG has the page's real size and
  pixel ratio. The helper takes it after the page's finite animations end, up
  to two seconds, and writes it into `.cache/browse/shots/`. The call returns
  its path, which the agent lists in its report for the lead to send. A shot
  covers only what the viewport shows: an element or a region that reaches
  past it fails, so shoot the parts the viewport shows or set a larger
  viewport with `jush.emulate({ viewport })`.
  - It is the one way to take a picture of the slot's browser. A script's
    `page.screenshot`, or the `screenshot` of a locator or an element handle
    there, fails and names it, because a Playwright screenshot goes through
    Playwright's own session, which drops the page's pixel ratio until the
    page loads again.
- `jush.timeline(action, [0, 100, 1500], { region })` runs the action and keeps
  the browser's frames painted nearest to those milliseconds after it, for the
  moments between a click and its result. A full screenshot takes about 100 ms
  and could not show the 100th.
- `jush.pixel(x, y)` reads a color.

### The network

The browser loads the web app through the tool's forwarder on 33*n*3, because
the browser's own emulation can neither slow a WebSocket nor drop one without a
close. The `jush.net` helpers apply to the app's requests and sockets. The
development server's own files stay fast. The helpers are:

- `jush.net.latency(ms)`
- `.bandwidth(kbps)`
- `.offline()`
- `.unreachable()`: the page's traffic goes nowhere while the browser still
  reports a network.
- `.cut(pattern)`: sockets close without a close frame, as a lost connection
  does.
- `.stall(pattern)`: open connections go silent without closing, as one the
  phone's system cut while the page was in the background, while new ones still
  work.
- `.reset()`

The web app's live-update connection bypasses the forwarder, so a restart of
the tool never reloads the page.

### Other helpers

The following helpers cover the remaining needs of a check:

- **Input Playwright cannot give.**
  - `jush.ime(text, { into })` composes text through an input method and
    commits it, as a Chinese or Japanese input method does. The confirming
    Enter comes in the order the page's engine gives it: in Chromium during the
    composition, in WebKit just after it ends. `{ commit: 'escape' }` cancels
    the composition instead.
  - `jush.webkit()` opens a signed-in WebKit page for the call, with the slot's
    screen, pixel ratio, theme, locale and time zone, for checks that Safari's
    order of events matters to.
- **A browser that stops answering.** A browser that stops answering for 5
  seconds ends the call, whatever the script waits on, with "the browser did
  not answer". The tool terminates the browser, and the next call starts a new
  one.
- **Focus rings.**
  - `jush.focusRings({ root, name, shots })` Tabs through the page, then
    focuses what Tab skips. It reports each focus ring an ancestor clips or an
    element above covers, with the side and pixels cut and a picture of each.
  - `jush.focusRings.of(locator)` reads a ring a state draws.
  - A list that keeps the focus and marks a row by `aria-activedescendant` is
    read at that row.
- **Conditions.** `jush.emulate({ viewport, scale, theme, device, locale,
  timeZone, platform })` applies to the page as it is, without reloading it, and
  returns after the page has drawn a frame under them. The theme reaches the
  gallery's own setting too. `platform` (`'mac'`, `'windows'` or `'linux'`) is
  the system the page reads from `navigator.platform` and its user agent.
  - The conditions are the slot's, kept for its later calls and every page of
    it.
  - The tool is their one owner. A script's `page.setViewportSize` and
    `page.emulateMedia({ colorScheme })`, on any page of the context, are
    `jush.emulate` under Playwright's names, because a second session setting
    them would undo the tool's at the next reload.
  - `jush.grant(permission)` gives a permission such as the clipboard or local
    network access.
- **A hidden page.** `jush.hide({ page })` puts a blank tab in front of the
  slot's page, or of `page`, which then reads `document.visibilityState` as
  `hidden` and gets `visibilitychange`. `jush.show({ page })` brings it back, as
  the call's end does. A tab the script brings to the front hides nothing,
  because the tool emulates focus on every page.
- **Downloads.** A download lands under its own name in the slot's
  `.cache/browse/downloads/`. Playwright's `download` event never comes,
  because the tool attaches to the browser without Playwright's defaults,
  whose focus emulation only Playwright could turn off.
- **The gallery.** `jush.gallery('/session?view=blocks')` opens a specimen page
  of the slot's gallery.
- **Any language.** A helper finds a control by its role and a `data-*` hook
  the web-ui component carries for it (`data-composer`, `data-add-device`,
  `data-pairing-code` and the like), never by its words, so a check runs the
  same with the page in any language.
- **Frames.** `jush.frames(probe)` runs `probe` in the page at every frame the
  page draws and returns what it read each time, for a check that a list never
  shrinks or a row keeps its place across a transition.
- **Watching.** `jush.log.console()`, `.network()` and `.sockets()` return what
  the page logged, requested, and sent or received since the browser started or
  since `jush.log.mark(name)`. They include what goes over a direct channel
  (`crates/runner-direct/src/lib.rs`), which no HTTP request shows: each
  operation as `direct <kind> <status> <path>`, the file watch's messages among
  the sockets'. The page connection's frames are told by their lane, such as
  `sent lane 3 conversation c-1 {"type":"open",…}`.

### The product's other parts

The following helpers drive the product itself:

- **Messages.** `jush.message(text)` replaces a draft of text and sends the text
  in the open conversation. It waits for its turn to end, not for the subagents
  and background jobs it started. `jush.turn()` after it waits for those too.
  - `jush.message(text, { files })` attaches the files through the composer and
    waits until each shows as its capsule.
  - A draft that holds files makes it fail before it writes, naming them,
    because writing over the draft would delete them.
  - It fails at once, with the page's words, when the page marks the message
    not delivered or the turn ends with an error.
- **Runners.**
  - `jush.runner()` starts the slot's built runner with its own installation
    folder under `.cache/browse/` and pairs it through Add Device, or reuses
    the one it paired.
  - `jush.runner.stop()` and `.start()` stop and start that same runner, as a
    device that goes away and comes back.
  - `jush.runner({ fresh: true })` pairs a new one.
  - `jush.device(name)` has the open conversation run on that device, through the
    header's device menu, before its first message. Without it a conversation
    runs on the Cloud, which the development setup stands in with a scripted
    machine whose home is a temporary folder: no `ANDROID_*`, no Android
    virtual devices, no simulators of the person's machine. A conversation that
    has messages asks before it moves, so the call fails and says so.
  - `jush.runner({ backend })` and `.start({ backend })` have the runner reach
    the backend at another address, such as a local proxy that stands in for a
    CDN's edge.

### The scripted model

A check that needs a transcript of a certain shape, arriving at a certain
pace, writes it itself. `jush.model.answers([...])` queues the model's replies
to the next requests of a turn:

```js
await jush.model.answers([
  [{ think: 'The year is asked for.', ms: 400 }, { run: 'date +%Y' }],
  [{ say: 'It is **2031**.', ms: 800 }],
])
await jush.message('What year is it?')
```

The slot's tool serves an Anthropic-compatible Messages endpoint on the
slot's model port (33*n*4), as `xtask dev`'s echo model does, and
`jush.model.answers` adds it to the slot's backend as a provider entry named
Scripted and chooses it in the composer's model menu. Everything between the
endpoint and the page is the product's own: the backend's provider, the agent,
the command's run on the device, the page's connection.

- **An answer** is the reply to one request: its steps in order.
  - `{ think, ms }` is thinking and `{ say, ms }` is Markdown text. Either
    streams word by word over `ms` milliseconds, or arrives at once without
    `ms`.
  - `{ run }` is a shell command, which ends the answer as a tool call, with
    the runs right after it as the same response's calls, which run
    together. The backend runs them and asks again, which takes the next
    answer. With
    `background: true` the call returns at once and the command runs on;
    with `service: true` it returns once the command's output is quiet; with
    `device: 'name'` it runs on that device of `jush device list`.
  - `{ wait }` is a pause of so many milliseconds.
  - `{ stop }` ends the reply for that reason, such as `'refusal'` or
    `'max_tokens'`.
  - `{ fail, type, message, headers }` refuses the request with that HTTP
    status in place of a reply, such as
    `{ fail: 529, type: 'overloaded_error', message: 'Overloaded' }`. The
    backend tries an overload, a rate limit and a network failure four times,
    and each try takes an answer.
  - `{ to }` keeps the answer for a request whose JSON holds that text, such as
    a word of its conversation's first message, when several conversations or
    agents ask at once.
- **A turn's request that finds no answer queued** gets one line of text, so a
  turn always ends. The queue lives as long as the tool's server, which starts
  again when the tool's code changes.
- **A request that offers no tool**, such as one for a conversation's title, is
  no step of a turn. It takes no answer and gets a fixed line.
- **Its usage** is Jush's own estimate, a token for each 4 bytes of the
  request's JSON and of the answer's text, so the context indicator and
  compaction see the conversation at its size. A turn's request reads from
  the cache the whole blocks it starts with (tools, system prompt, messages)
  that an earlier turn request started with too, as a vendor's prompt cache
  does, each conversation and agent with its own prefix. A request whose
  start changed reads less, which the cost card counts as a miss once it
  reads at least 2,000 tokens and 5% less than the agent's call before it.
  `jush.model.forget()` drops the cache with the queue.
- `jush.model.requests()` returns what the backend asked, each request with its
  JSON and the answer it took. `jush.model.left()` returns how many answers
  are still queued.

### The transcript's ruler

A transcript that twitches does so for a frame or two, when several things
happen at once: a reply streams, a row folds, the reader scrolls. No
screenshot shows that, and no person can watch for it in every state. So the
tool reads the transcript in every frame the page paints, and judges each
frame by rules that say what a reader must see.

For example, a reader scrolls up into an earlier answer while a new one
streams below. From then on, the paragraph at the top of the view must stand
where it is, in every frame, until the reader scrolls again:

```js
const seen = await jush.transcript.watch()
await jush.message('Summarize the changes.', { wait: false })
await seen.grown(200)
await page.locator('[data-transcript]').hover()
await page.mouse.wheel(0, -700)
await jush.turn()
console.log(jush.transcript.judge(await seen.stop()))
```

**What a watch reads.** `jush.transcript.watch()` reads the transcript the
page shows, by the hooks its components carry (`data-transcript`,
`data-transcript-end`, `data-transcript-earlier`, `data-row-key`,
`data-session-surface`, `data-scroll-to-bottom`, `data-composer-send`),
and nothing of the list's own scroll state. So the same watch
and the same rules judge any list that carries the hooks, however it is
built. In each frame it reads the following:

- Where each row stands in the view, and how tall it is
- Every block of text in view, such as a paragraph or a list item, each
  named the same from frame to frame
- The scroller's position and size
- Whether the Scroll to Bottom control is shown
- Which conversation's list it is and, in a development build, where its
  transcript ends if the page includes the end

A frame is read as it is painted, by the last script the frame runs: after
the page's own animation-frame callbacks and resize observers, where the list
lays its rows out, and before the paint. A read after the paint would also
see what the page did since, such as a key it handled, which that frame never
showed (`packages/browse/src/transcript/probe.ts`).

A watch also notes what the reader does, at the time the event happened: a
wheel's turn, a touch, a held pointer, a key that scrolls, a row opened or
folded, a message sent, the Scroll to Bottom control, and the page going to
the background.

An event can wait in the browser's queue. The watch records which list
received it and which frame can first show it, so reversing the wheel doesn't
change the direction expected of a frame the watch already read. It checks
for the Scroll to Bottom control only on a list with its own dock, not on a
subagent's list.

A minimized or collapsed window can keep a list on the page without showing
any of it. The watch records no list until it has a visible area. When the
window opens, the watch measures the rows in scroll pixels, so scaling the
window doesn't count as scrolling its content. If the returning list has
content (`data-transcript-blocks`) but draws no rows, the watch reports a
blank. It doesn't count the time the list takes to load that content.

A watch's `shown()`, `grown(px)` and `still(ms)` wait for what the list shows,
so a script acts at the same point of a transcript on a fast machine and a
slow one. `stop()` returns the recording.

**The rules.** What the reader is doing decides which rules a frame is held
to. The rules decide that from what the reader did, never by asking the list:
whether the list follows its end is one of the things judged.

| The reader | What every frame must show | The violation |
| --- | --- | --- |
| Follows the end | The end is in view, or the list glides to it and reaches it once it stops growing | `end-left` |
| Follows the end | No row in view moves down, unless the view got taller or the dock shorter by as much | `moved-down` |
| Reads above the end | The block at the view's top stays in place, even on return unless the end changed | `place-moved` |
| Returns to a conversation whose end changed | The first frame shows the new end | `end-left` |
| Scrolls | The rows go the way the scroll goes | `pulled-back` |
| Scrolls | The rows and their text move as one: a row moves with the row above it, which takes it along by as much as it grew or shrank, and a block of text moves inside its row by no more than the row grew or shrank | `moved-apart` |
| Opened a row | The row's top stands where it stood | `control-moved` |
| Folded a row | The control stays in place unless the fold takes the end above the old scroll position. Then the header can move down only by that difference. | `control-moved` |
| Any | No part of the view taller than a line shows no row | `blank` |
| Any | The Scroll to Bottom control shows while the reader reads above the end, and only then | `scroll-to-bottom` |

A reader follows the end until their own scroll takes the view up by more
than brings the end out of view. They follow it again once they scroll down
to it, send a message or use the Scroll to Bottom control. A tap, a click on
text or a wheel's smallest turn leaves a reader who follows the end following
it. The distances are the product's own
(`packages/web-ui/src/composables/scroll-bottom.ts`).

Switching lists ends a scroll at the last frame of the list it moved. A
wheel turn or flick doesn't carry over to the next list. Sending a message
or clicking Scroll to Bottom still asks for the end of the original list,
even if the next frame shows another list.

On return, the watch compares the end in the last frame with the end in the
first frame back. If either is unknown, it checks that what the reader was
reading is still in place. The bottom of a page of older history isn't the
end of the transcript, even if the next page failed to load.

The rules have the following limits:

- A list the recording first sees above its end is taken for one the reader
  reads. The rules cannot tell that it should have opened at its end.
- `moved-apart` sees a move of some rows or blocks against the others. All
  the rows in view sliding together it cannot tell from the reader's scroll.
  It holds while the reader's hand is on the list: a wheel's turn, a finger
  or a held pointer, and a flick's momentum. Blocks in a scroll area of their
  row's own, such as a command's output, are not read, since the reader
  scrolls them inside the row.
- After the reader opens or folds a row, the list follows its end or not by
  where that left it, a moment later. There the Scroll to Bottom control
  tells the rules which, and they hold the list to it from then on.

`jush.transcript.judge(recording)` returns the violations, each with the
rule, when it began, how many frames showed it and the largest distance.

A ruler that reports nothing proves nothing until it is seen to report a
defect. `jush.transcript.planted()` plays scenes in which the script itself
moves the list as a defect would
(`packages/browse/src/transcript/planted.ts`), and prints whether the rule of
each reported it. It also plays a list at rest, which no rule may report. Run
it after any change to the rules or to what a watch reads.

**Scenes.** A scene is a conversation the scripted model writes and what its
reader does meanwhile (`packages/browse/src/transcript/scenes.ts`). It says
nothing of what the list should do, since the rules judge every frame of it.
`jush.transcript.run()` plays every scene, each in a new conversation, and
prints each one's violations. `jush.transcript.run('read-earlier')` plays the
scenes named. Each recording is written to `.cache/browse/transcript/`. A run
leaves the slot's screen and network as it found them.

The web app's development server sends the page each module that changes,
and the page then makes its components anew, the list among them, which
places itself again. A scene the server reloaded a module in is played
again, since the jump it shows is the reload's.

A change to the transcript's list is checked by playing the scenes before and
after it. A twitch someone saw becomes a scene first, which shows the
violation, and the fix makes it go.

### WebKit's capabilities

`jush.webkit()` uses Playwright's WebKit, not the Safari app. Its pages do not
advertise push notifications: the native endpoint is disabled, even though
Playwright exposes the JavaScript API. Push notifications need an actual Safari
check; the rest of a WebKit check still uses service workers and offline storage
normally.

## One browser per slot

The first call of a slot starts a browser that lives between calls:
Playwright's Chromium, headless unless `--headed`, with its own profile in the
slot's `.cache/browse/`, so cookies, storage and sign-ins never mix between
slots or with the user's browser.

The browser runs as a process of its own that the tool's server reaches over
the DevTools protocol. So when the tool's own code changes, only the server
restarts, with the agent's current code. The browser, its pages, what was typed
in them, `keep`, the network settings and the logs stay as they were. A call
starts the browser again when it crashed or hung: its process does not answer,
or a page of it does not let the tool attach.

The slot comes from the working directory: slot *n* for `../jush-slots/n`, slot
0 for the user's own checkout.

For a person at a shell, `bun browse up`, `bun browse down`, `bun browse stop`
(the browser) and `bun browse help` do what the helpers of the same names do.
Nothing else is a command: a check is a script.

## Whose tool it is

`bun browse` is ordinary code of this repository, and every agent changes it as
part of its own work:

- A check that needs what the tool lacks adds it to `jush`.
- A helper that misleads or breaks is fixed then, so the next agent has it.

What Playwright already does is never wrapped: a helper exists only for what
this project needs and Playwright lacks. The code stays plain so that this
stays cheap: one file per helper under `packages/browse/src/jush/`, sharing the
browser, the slot and the failure reporting.

## What it is not

It is not the product's tests. Automated tests run without a browser of this
kind and never call a real model ([Testing](testing.md)). `bun browse` is for
the checks a person would do by looking, and for reproducing a bug before it
has a test.

It is not the app's shared browser pane either, which the lead keeps for
showing the user something.
