---
status: accepted
---

# A turn an ACP client shows marks nothing unread

Supersedes: 0310 (Only what the user asked for marks a conversation
unread), its rule that every message the user sends asks for the end of its
turn, and 0137 (Only what the user asked for notifies when it ends), the
same rule for notifications.

## Problem

Alex hands requests to Jush from Lark: With AI sends each one over ACP
(0414) and posts Jush's answer back in the Lark chat. Alex reads every
answer there. In Jush, though, each answer turns its conversation's dot
green, makes its title bold and counts in the browser tab, and Alex's phone
buzzes with a notification of the same answer. After an afternoon of
requests the sidebar is a column of green dots for answers Alex already
read, and the dot of a turn Alex started on the page and is waiting for
drowns among them.

The same happens to Alex in Zed: the agent panel shows the answer as it
streams, and Jush still marks it unread and notifies the phone.

A message an ACP client sends is the user's own message, so its turn is
one the user asked for (0310), and the end of such a turn marks the
conversation unread and notifies (0137). Both rules assume the user waits
for the answer somewhere other than where they asked. An ACP client is
where they asked, and it shows the answer.

## Decision

The end of a turn that answers an ACP client's prompt marks nothing unread
and notifies nothing when, at the rest that judges it, that client still
follows the conversation or was told the end before it left: the client
shows it, as a page in front of the user does. A turn whose client left
before it was told the end marks and notifies as today, since nobody saw
it.

```text
  turn started by           client at its end         dot     notification
  ------------------------  ------------------------  ------  ------------
  the page or the phone     -                         green   yes
  an ACP client             still following           none    none
  an ACP client             told the end, then gone   none    none
  an ACP client             gone before the end       green   yes
  another conversation      -                         none    none   (0310)
```

* A turn answers the latest message before its end, so a turn that a
  subagent's report wakes after the prompt was answered is the client's
  too, until a newer message arrives.
* Each end since the last rest is judged on its own: a turn the page asked
  for and an ACP client's turn that ends after it before the conversation
  rests still mark and notify for the page's turn.
* Failure is the same: a turn that failed while its client followed has
  no red dot, since the client answered the prompt with the error.
* An answer the user has not read yet stays unread: a turn an ACP client
  shows takes no mark away, it only adds none.
* A steer from the page into a turn an ACP client asked for keeps it the
  client's turn: the user wrote on the page, so the page shows it too.
* The blue dot of a running conversation, a credential request and what
  the agent sends with `jush notify send` are unchanged.
* Nothing changes in the protocol. Any ACP client gets this, With AI and
  Zed alike, by sending `session/prompt` and staying connected.

### Design

The transcript already decides, as a turn's inputs arrive, whether the user
asked for it. It now keeps every such end since the last take, each with
the message it answers, the turn of the latest `user` block before it:

```rust
// crates/agent-transcript/src/log.rs
pub struct AskedEnd {
    pub request: Option<TurnId>,
    pub id: BlockId,
    pub at: Timestamp,
    pub failed: bool,
    pub answer: Option<String>,
}

impl TranscriptLog {
    pub fn take_asked_ends(&mut self) -> Vec<AskedEnd>;
}

// crates/agent-session/src/lib.rs
impl AgentSession {
    pub fn take_turn_ends_asked_by_user(&self) -> Vec<AskedTurnEnd>;
}

pub struct AskedTurnEnd {
    pub request: Option<TurnId>,
    pub end: EndedTurn,
}
```

An edit that takes an end away drops it from the list, as it dropped the
one end kept before. When a compaction let go of the `user` block, the
blocks before the window still name it: `Earlier` keeps the turn of the
last one, which the store's earlier rows list in order.

The shard keeps the messages ACP sessions sent, which the sessions add,
note and release:

```rust
// crates/backend-user-shard/src/acp/shown.rs
#[derive(Default)]
pub(crate) struct ShownTurns {
    messages: RefCell<HashMap<ConversationId, HashMap<TurnId, Asked>>>,
    next: Cell<u64>,
}

struct Asked {
    session: u64,
    /// The session's connection while it follows; none once it let go.
    following: Option<CancellationToken>,
    /// A rest judged an end answering it.
    answered: bool,
    /// The ends its client was told.
    told: HashSet<BlockId>,
}

impl ShownTurns {
    pub(crate) fn session(&self) -> u64;
    pub(crate) fn add(&self, conversation: &ConversationId, session: u64, message: &TurnId, ended: &CancellationToken);
    pub(crate) fn holds(&self, conversation: &ConversationId, message: &TurnId) -> bool;
    pub(crate) fn remove(&self, conversation: &ConversationId, message: &TurnId);
    pub(crate) fn told(&self, conversation: &ConversationId, message: &TurnId, end: &BlockId);
    pub(crate) fn release(&self, conversation: &ConversationId, sent: &[TurnId], judged: bool);
    /// The newest of `ends` no client shows.
    pub(crate) fn unshown(&self, conversation: &ConversationId, ends: Vec<AskedTurnEnd>) -> Option<AskedTurnEnd>;
}
```

* A session adds its message before the message goes to the conversation,
  the first message that makes it included, so no end answering it can
  come first. It removes the message when the conversation does not take
  it, and when a cancel takes it out of the queue: the answer says
  `removed`. A message the turn took already, `gone_on`, may still be
  answered, so it stays.
* As it tells the client a `response` block, or an `error` block, it notes
  the end for its message that the block answers, unless the connection
  is cancelled: a client gone before the end was not told it, though the
  task may go on until its next wait.
* As it lets the conversation go or its task ends, it releases its
  messages: those whose client was told an end stay, no longer following,
  until the rest that judges them, and the rest go. When no rest waits to
  be judged, as `Shard::rest_pending` says from the work
  `follow_turn_end` notes, all go, since that rest came before. The
  tree's own status would not do: it stops running before the rest that
  judges it.
* An end is shown when its message is kept and either the client was told
  the end, or the session follows and its connection's token is not
  cancelled. The token matters because the session's task may still wait
  on the agent after its connection closed, and notices only after.
* `Shard::follow_turn_end` takes the ends at every rest and asks
  `ShownTurns::unshown`. It marks and notifies only the newest end no
  client shows, so the dot and the notification still never disagree, and
  logs `conversation.turn_end_shown` when clients show all it took. The
  judgment forgets what clients were told, the messages of sessions that
  no longer follow, and each answered message of a session but the one
  the session's newest judged end answers. The ends are in the order of
  the path, not of what the session sent, so the page's Send Now that runs
  a later message first keeps the right one. Only a rewrite of the path,
  such as the page's Regenerate of an older answered message, answers a
  forgotten one again, and its end marks and notifies as the page's own
  action.
* Nothing new is stored: `ShownTurns` lives as long as the connections it
  counts, and a restart of the backend ends them. A turn whose client
  connects again only after it ended was not shown, and is marked.

An older page meets nothing new: the summary it reads is the same, with
fewer dots.

## Spike

None. The message a turn answers was the open point, and the transcript
holds its `user` block when it judges the end.

## Prior art

* **Zulip**
  ([notifications](https://zulip.readthedocs.io/en/latest/subsystems/notifications.html))
  sends a mobile push only when the receiver is off Zulip: no client of
  theirs has an event queue that would receive the message, or the clients
  that do have been idle for minutes. A client that receives the message
  shows it, so the push is held back. Jush holds back for the client that
  asked, which the protocol says is connected, with no idle timeout: an ACP
  connection has no input to measure attention by, and a client that
  stopped showing the session lets it go.
* Jush's own rule for pages (0136, 0137): the end of a turn notifies no
  session whose page shows the conversation in front of the user.

## Alternatives

* **By origin: a turn an ACP client asked for never marks or notifies.**
  Simpler, but a turn that ends after Alex closed Zed tells nobody.
* **The client marks it read with `POST /conversations/:id/read`.** Only an
  ACP client that knows Jush's web API could, with the session's cookie,
  and the notification would still go out.
* **A setting per client.** Nothing the user would choose differently: a
  client that shows the answer has shown it.

## Open questions

* Should a turn an ACP client shows still notify the phone when the client
  is idle, as Zulip's idle desktop does? ACP gives no sign of attention, so
  this decision says no.
