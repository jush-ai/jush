---
status: accepted
---

# An agent hands a screen task to Skydive

## Problem

Alex asks the agent to order a blue mug in a web shop. The agent takes a
screenshot, thinks, clicks and takes the next screenshot, and Alex waits for a
request to the model at every step.

Skydive, which comes with a ChatGPT subscription, does the same from a live
picture. It watches the screen as video and answers with clicks and keys, a
fraction of a second apart. Jush has the screens, `jush browser` and
`jush mobile`, and the subscription, and no way to bring them together.

Skydive is not a model for a conversation. It takes video, and it gives input
actions and short texts: it has no tools, no files and no long answers.

## Decision

`jush skydive` hands one task on one screen to Skydive, which carries it out
to the end. It is a command, not a subagent: it is in no agent tree and has
no transcript.

```text
$ jush skydive run --surface "$(jush browser surface t1)" \
    "Order the blue mug."
sd1 started on Browser t1.
Skydive: May I place the blue mug order for $49.00 using the card ending
4242?
sd1 stopped after 3 s.
Its last picture: /tmp/jush/4f2a/skydive/sd1.png
Answer or go on with jush skydive send sd1 "<text>".

$ jush skydive send sd1 "Yes, place it."
sd1 goes on, on Browser t1.
Skydive: Order placed. Order number: 4821.
sd1 stopped after 2 s.
Its last picture: /tmp/jush/4f2a/skydive/sd1.png
```

| Command | What it does |
| --- | --- |
| `run --surface <address> "<task>"` | Starts a task and prints what Skydive writes, until it stops |
| `send <id> "<text>"` | Tells a running task something, or goes on with a stopped one, as `run` does |
| `list` | The conversation's tasks, each with its screen and state |
| `show <id>` | One task: its texts, its state and its last picture |
| `stop <id>` | Ends a task's connection at once |

### When the agent hears of it

`run` ends when Skydive gives control back, and a command's end is what wakes
an agent already. What Skydive writes while it works goes to the command's
output and wakes nobody.

When the user goes on with a stopped task in its window, no command of the
agent runs, so the task's end wakes the agent on its own: the agent reads what
the user and Skydive wrote and how the task ended, and the conversation shows
a row, **Message from Skydive: Browser t1**. A task the user went on with and
then stopped wakes nobody, unless the agent told it something meanwhile.

Skydive gives control back in one way, whether it is done or has a question:
it writes a text, then says stop. The protocol doesn't tell the two apart, so
Jush doesn't either. The agent reads the text and the last picture, and
decides.

The connection closes at every stop, so a question that waits an hour costs
nothing. `send` connects again with the memory Skydive left with the task, and
Skydive goes on where it was.

There is no limit on how long a task takes. A connection on which Skydive has
neither acted nor written for 30 seconds is closed and reported as stopped
without a word: it is open, so it uses the subscription, and nothing is
coming. The longest pause of a working task in the spike was 1.2 seconds, on a
screen that answers at once; the 30 seconds are measured again on real pages.

### The user's window

A task opens a **Skydive** tab in the work, beside Browser and Simulators.

```text
+- Skydive · Browser t1 -------------------------------------------+
| * Working · 0:18                                          [Stop] |
|                                                                  |
|        the picture Skydive gets, with a mark at each click       |
|                                                                  |
|------------------------------------------------------------------|
| Order the blue mug.                                              |
| Skydive: May I place the blue mug order for $49.00 using the     |
| card ending 4242?                                                |
| [ Message Skydive                                        ] [ ^ ] |
+------------------------------------------------------------------+
```

- The states are Working, Stopped and Failed. The texts and the message field
  keep their room in every state.
- A message from the window does what `send` does. The command's output says
  what the user wrote, and that the user stopped the task, so the agent knows
  it and doesn't go on by itself.
- The window takes no clicks on the picture. The screen has a window of its
  own, the browser's or the simulator's, where the user works on it.
- Closing the tab stops the task.
- The tabs close by themselves. Once the conversation stops running, each task
  that ended loses its tab: its words are in the conversation, and `list` and
  `show` still find it. The tab the user looks at stays until the user looks
  away, for up to a minute more. Going on with a task opens a tab again. The
  browser keeps its agents' tabs for 30 minutes, since a page is worth going
  back to; a finished task's window is not.

### A surface

A surface is a screen that something offers to operate: pictures one way,
input the other. Skydive knows no browser and no simulator, and they don't
know Skydive.

`jush browser surface <tab>` and `jush mobile surface <device>` print the
address of one, a local socket that only the device's user can open. Any
program that listens on such a socket and speaks the protocol is a surface.
One operator uses a surface at a time.

The protocol is the live view's, whose frames and input types the browser and
the simulators share already (`crates/live-view-protocol`):

```rust
/// What a surface says, in a control frame. Its pictures follow in video
/// frames, H.264 as the live view codes them, or in picture frames, a JPEG
/// each, for a program with no encoder.
pub enum SurfaceMessage {
    /// First, and again whenever the pictures start over, as when the size
    /// changes: the surface's name, and the size its input's coordinates
    /// are in.
    Screen { name: String, width: u32, height: u32 },
    /// The screen took all input before this mark.
    Taken { mark: u32 },
    /// The picture before this message and all after it show what the input
    /// before this mark did.
    Reached { mark: u32 },
    /// The surface is gone, such as a closed tab, or another operator uses
    /// it.
    Gone { reason: String },
}

/// What an operator says.
pub enum OperatorMessage {
    /// First: the platform whose shortcuts its keys are, which the surface
    /// turns into its own, as Command+A into Control+A.
    Hello { platform: Platform },
    /// The live view's input, in the screen's coordinates.
    Input { input: ViewerInput },
    /// Releases every key, button and finger the operator holds.
    Release {},
    /// Asks for `Taken` once the screen took the input before this, and for
    /// `Reached` once a picture shows what it did.
    Mark { mark: u32 },
}
```

The pictures of a tab leave out what Chrome draws in a window of its own. The
list of a select is one, so an operator would choose from it blindly. While a
program or a viewer watches a tab, a select opens its list in the page instead,
with CSS's `appearance: base-select`, and has its own look again once the list
closes.

A tab keeps its size while a program operates it. Another size would move the
page's buttons under actions that are planned already. A window the user opens
meanwhile shows the page scaled down to fit. `viewport set`, and the window's
choice between a web page and a phone's, answer that the tab is busy. Once the
task stops, the tab takes the action it was given last, and then the window's
size: a click given just before the stop landed beside its button in 3 of 3
runs when the size came first.

Each tab has a Chrome window of its own. Tabs shared one before, and a tab
sized for the user's window cut the picture of every other tab in it, the one
Skydive works on included.

A screen that changes its size by itself, such as a phone that is turned, still
can: the pictures Skydive gets change with it, and Jush tells Skydive the new
size.

### Actions

Skydive plans several actions on one picture and sends them together. The
device gives them to the screen one at a time, each once the screen took the
one before, and an action counts as done only then. So a slow screen never has
actions waiting that nobody can take back, and Skydive hears the truth about
each. Two rules keep a plan from acting on a screen that has moved on:

- **A message drops what is planned.** The actions the screen was not given
  yet are answered as skipped, and Skydive plans again with the message. A stop
  drops them too, and so does a new size, as they aim at the old one.
- **A plan whose picture doesn't show the last action is dropped.** Running it
  would do that action twice, such as pressing Place Order again. A busy
  screen takes an action late, and the pictures wait for the slowest viewer,
  the user's own window included, so no time tells which picture shows an
  action. The device sends a mark behind each action. Once the page drew what
  the action did, the surface has its capture code the screen once more with
  that mark, and answers the mark right behind that picture, in order with the
  others.

Skydive sends its stop together with its last actions, and a slow screen may
still be working through them. So a task ends once the pictures show the last
action: whoever hears that it stopped goes on from the screen as it is left.

Jush doesn't offer Skydive the `confirm` action. It is a pause that ends by
itself: without an answer in five seconds, Skydive goes ahead. Without it,
Skydive asks with a text and stops, and nothing happens until it is answered.

### The connection

```text
device                        backend                      OpenAI
jush skydive run
  jush-skydive -- offer ----> plugin-skydive
                                port.start_realtime
                                  provider-codex -- POST -> /realtime/sd
  jush-skydive <- answer ----
  jush-skydive ====== pictures, actions: WebRTC ==========>
```

- The backend sends the offer with the account's sign-in, as it sends every
  request of the subscription. The media goes from the device to OpenAI
  without the backend.
- An offer without an answer after 45 seconds ends the task as failed, so a
  command never waits for a server it lost.
- What the task was told stays with it until Skydive's memory holds it. A
  connection that fails before that leaves it to the next one, which says it
  first: `send` then goes on with the whole task, not with its last message
  alone.
- The device connects by UDP, or by TCP on port 443 where UDP is blocked.
- Live pictures are H.264 High profile, and Skydive takes Constrained
  Baseline only, so the device decodes them, scales them to at most 1920 x
  1088 with sides that are multiples of 16, and codes them again.

OpenAI refuses the offer from some places: the same offer is accepted from one
network and refused from another. So the offer goes out as the subscription's
Connect Through says, and when it is refused there, from the device that runs
the task. This is the route Connect Through has today, in which the device's
runner makes the request and holds the account's token for it. It is used only
for the user's own subscription on the user's own unrestricted device, never
for one an administrator shares. OpenAI gives no reason: it answers `Forbidden`,
once also to a network whose offers it accepted before and 44 seconds later. So
when both are refused, the command says to try again, and names Connect Through
for a place that is refused each time.

```rust
/// Port: opens a realtime session of `kind` on the user's subscription.
StartRealtime { kind: RealtimeKind, session: Value, sdp: String },
/// Its answer.
RealtimeStarted { id: String, sdp: String },
```

### What is stored

On the device, in the conversation's scratch directory: the task's texts, its
last picture and Skydive's memory, most of it encrypted by OpenAI. The backend
stores the tab. When the directory is cleaned up, `send` says that the task
can't go on.

### The plugin

Skydive is a plugin of its own, on from the start, and Settings turns it off
as it does any other. The service has no public interface: OpenAI can change
it or refuse other clients at any time, and `run` then says what the service
answered.

### Work packages

1. `jush skydive` with its window, and `jush browser surface`.
2. `jush mobile surface`.

The computer's own desktop is not part of this.

## Spike

A prototype ran the real service against a drawn test screen of 1280 x 720,
unless a row says otherwise. A task took 2 to 10 seconds, connecting included,
but for the one run below that got no stop.

| Question | What it showed |
| --- | --- |
| Do the pictures and coordinates work? | Yes. It clicked the exact center of a square at 1280 x 720 and 1920 x 1088, and the right row of a 448 x 976 phone screen |
| Does it say when it is done? | Yes, once the client answers its memory updates. The first prototype didn't, and no stop came in 20 seconds |
| Does it ask? | Before a purchase, yes, in 4 of 4 runs that didn't say the user had approved it. With the approval in the task it placed the order |
| Does it go on after a new connection? | Yes. It asked, the connection closed, and "Yes, place it." on a new one placed the order |
| Does it go on after a stop in the middle? | Only as a new history that holds the old one, with the request under way marked done: stopped after 3 of 12 buttons and told to go on, it pressed the other 9 once each. Resuming the history, as the service also offers, brought neither an action nor an answer in 30 seconds, in 2 of 2 tries |
| Does a message in the middle work? | Only with the first rule. Told in the middle to go no further than button 5, both runs without it clicked all 12, whose clicks had arrived at once, and one reported 8. With the rule, 10 of 10 runs stopped at 5 |
| Does it repeat an action? | In 1 of 5 runs without the second rule it clicked two buttons again, on a picture from before the first clicks. With a rule that compared with the time an action was sent, none in 11 runs on the drawn screen, but a real page on a busy Mac got one mug twice. A rule that gave a taken action 100 ms to show held in 10 orders, until the user watched too: a window that took the pictures slowly held them back for longer, and one mug was bought twice. With the rule above, none in 5 orders with both windows open, and no plan was dropped. On a page that turned another color at each of 80 clicks, on a Mac and a Linux device, no picture of a click came later than its mark's answer, which took 0.1 to 0.4 seconds |
| Does it work on a real page? | Yes. A test shop took an order of two mugs, with scrolling, a form and a select, in 9 to 18 seconds. Without the select's list in the page, 5 of 6 orders on a Mac went out with the wrong delivery |
| When is an action done? | Once the screen took it. When the device answered each action as it was handed over, a page that needed 1.5 seconds for a click, and changed its size on the way, got 6 of 12 clicks in 3 of 3 runs: Skydive had heard that all 12 were done, and stopped. With one action at a time, each answered once it was taken, all 12 were clicked once each in 3 of 3 runs |
| May the tab change its size meanwhile? | No. With buttons that move with the page's width, a new size in the middle made Skydive miss or press wrong buttons in 6 of 6 runs, although the device drops the plan as soon as it hears of the size: a slow page takes several clicks before |
| Can the results be sent one by one? | No. The service refuses events past a few unacknowledged ones. In the one run where it did, no stop came. Results go together, at most 32 in one event |
| How many results does one event hold? | 32. In 2 of 2 runs the service read events of 25, 31 and 32 results and refused every one of 33 to 129 as invalid. Before Jush kept to it, a task that planned three times during one slow click lost the results of all three plans, and Skydive stopped at button 3 instead of 5 |
| Where may the offer come from? | One home network: accepted. One data center in France: 403, while other requests of the account worked there. Whether the country or the kind of network decides is not known |
| Where may the media come from? | The data center that the offer was refused from works, with an offer sent from the home network |
| Does the device's route work? | Yes. In a server made to treat its own offer as refused for its place, the offer went out from the task's device, and the task ran |

Not tried: the service's own safety stops.

What it can't do: it refuses to type a sign-in code, also when the task says
that the user gave it. The agent types it with `jush browser`, then sends the
task on.

It uses the subscription's own limit, which has no separate part for Skydive.
The service reports the limit in whole percent, too coarse to say what one
task costs.

## Prior art

- [freefall](https://github.com/colonelpanic8/freefall) puts Codex above
  Skydive as a planner that looks at the screen every few seconds and reads
  Skydive's reports by a prefix. Here the agent hears only when Skydive stops:
  nothing is polled, and no words are matched. Its handling of memory and of
  TCP candidates is followed.
- [ripcord](https://github.com/INotSleep/ripcord) documents the protocol,
  the `confirm` action's timeout among it.
- [skydive](https://github.com/kevinjosethomas/skydive), a Python client,
  skips actions planned on old pictures, as the two rules here do.

All three send the offer from the computer that is operated.

## Alternatives

- **Build it into `jush browser` and `jush mobile`.** Each would carry the
  connection, the window and the commands again, and another screen could not
  use it.
- **A subagent whose model is Skydive.** A subagent has a transcript, tools
  and instructions, none of which Skydive takes.
- **Allow and Deny buttons, on the `confirm` action.** A second way to ask
  beside the text, with a timeout that goes ahead.
- **The backend opens the encrypted connection through the device**, so that
  the device never holds the token. It is stricter, and a new transport for
  one request; the user's own device is trusted with the token by Connect
  Through already.
- **Send the pictures through the backend.** Every frame would cross the
  server twice, and the media works from everywhere tried.

## Open questions

None.
