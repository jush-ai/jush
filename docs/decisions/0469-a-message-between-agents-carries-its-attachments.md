---
status: accepted
---

# A message between agents carries the attachments it names

## Problem

Alex sends a photo of a garden, `a1`, and asks for a plan of it. The agent
starts a subagent, which draws the plan, uploads it and ends its report with
`<attachment id="a1" />`: the subagent is a conversation of its own, and the
plan is the first attachment there. The agent repeats the line in its reply,
and Alex sees the photo again, because `a1` of this conversation is the photo.
In a conversation without an `a1`, the reply shows a missing attachment.

The other direction fails too. The agent writes "plan the garden in
`<attachment id="a1" />`" in the subagent's brief, and the subagent's
`jush attachment download a1` finds nothing.

Until a subagent became a conversation (0465), all agents of a conversation
shared its attachments and their numbers.

## Decision

An attachment a message names goes with the message, as a file does with a
forwarded mail. The recipient's conversation gets the attachment under a
number of its own, and the message arrives with that number:

```text
  the subagent's report             what the agent reads
  <attachment id="a1" />     ->     <attachment id="a4" />
  a1 = plan.png, there              a4 = plan.png, here
```

The agent shows the plan with `<attachment id="a4" />`, and `a1` stays the
photo.

* It holds for every message from one agent to another: a subagent's brief,
  `jush agent send` both ways, a subagent's report, `jush conversation send`,
  and the notice `--wake-when-done` asks for, which carries the last answer.
  It also holds for the last answer that a run of `jush schedule create
  --when-done` brings from another conversation; the run's prompt keeps its
  numbers, since they are those of the conversation it wakes.
* A message names an attachment by its tag, `<attachment id="a1" />`, with or
  without the other attributes, on a line of its own or within one. A bare
  `a1` in a sentence stays as it is, since it can mean anything.
* The same bytes keep one number: an attachment the recipient's conversation
  has already is named by the number it has there, as an upload of the same
  file is.
* A tag that names no attachment of the sender's conversation stays as it is.

The copy is made before the message is sent or kept for later, so a message
delivered again after a restart names the same numbers:

```rust
impl Shard {
    /// Gives `to` the attachments of `from` that `text` names, and answers
    /// `text` with the numbers they have in `to`.
    async fn carry_attachments(
        &self,
        from: &ConversationId,
        to: &ConversationId,
        text: &str,
    ) -> Result<String, String>;
}
```

Only the attachment's row is copied, with the sending agent as the one that
stored it. The bytes are a blob of the user's, which stays while any
conversation names it. Everything else about attachments stays as it is,
because each conversation still holds every attachment its transcript names:
the page's cards, downloads, forks, shares, deletion and the collection of
blobs.

The descriptions of `jush agent spawn`, `jush agent send` and
`jush conversation send` say that an attachment named by its tag goes along.

Messages delivered before stay as they are.

## Spike

None yet. The copy uses what an upload uses to give a number and to find the
same bytes.

## Prior art

* [Agent2Agent](https://a2a-protocol.org/latest/specification/#416-part): a
  message between agents is made of parts, and a part is a text, a file or
  data. The file travels in the message, as its bytes or as a URL. This record
  does the same within one user's conversations, where the copy needs no bytes.
* [Agent Development Kit](https://adk.dev/artifacts/#namespacing-session-vs-user):
  an artifact belongs to one session, or, with the prefix `user:`, to all
  sessions of its user. The two alternatives below keep files at such a place
  instead of sending them.

## Alternatives

* **Keep a subagent's attachments in the conversation that started it**, with
  one sequence of numbers for both, as before 0465. A worker of a project's
  pool has no one such conversation: any conversation of the project sends to
  it, and it outlives the one that started it. Every reader of a subagent's
  transcript, the page, history, shares, forks and the collection of blobs,
  would also have to look into a second database.
* **One store of attachments for the user**, with numbers unique across all
  conversations. It needs no copies, but numbers reach the thousands, every
  existing number changes, and a deletion or a share has to find out which
  conversations use an attachment.
* **Pass files by path.** It fails for a file the user sent, and between
  agents on different devices.

## Open questions

* Is a tag enough, or should a bare `a1` in a message be carried too? This
  record says a tag is enough.
