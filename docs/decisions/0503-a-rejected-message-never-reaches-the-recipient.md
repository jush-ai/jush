---
status: accepted
---

# A rejected message never reaches the recipient

Supersedes, in part: 0336 (A conversation hears when another one finishes)
and 0420 (An answer to another conversation reaches the agent that wrote),
where the recipient reads a promise of an automatic reply.

## Problem

Alex asks a printer for a proof. The printer's last turn failed, so the
session puts the request in that turn without waking the printer. Saving
it fails. The sender sees an error and asks again. When Alex returns to
that conversation, the printer gets both requests. If the server had
restarted before the second request, the printer would have received only
one.

## Decision

Give `jush conversation send` a rejection the sender can act on:

- **Not sent.** Fix the problem and try again. The recipient can't take
  this attempt, even if another save succeeds later.
- **Delivered, but the request for a reply failed.** Don't send the
  message again. `--wake-when-done` asks for a separate service after
  delivery. Its failure can't undo delivery.
- **No result.** Delivery is unknown. A broken output pipe, a lost
  connection or a killed command isn't a rejection. Don't retry on the
  exit status alone.

The recipient knows only that the sender asked for the main agent's last
answer, not whether the request was saved. Say that it was requested.
Keep explicit sends for earlier updates, and keep the rule that a stopped
or reassigned member gets no automatic reply.

Each invocation still sends a new message. `--agent` still chooses the
recipient. A retry addresses that agent as it stands then. If `new`
created a conversation but couldn't send its brief, send just the brief
there, not another `new`. Keep the request for a reply on that send.
Attachment copies can outlive a rejection. Resolve references from the
sender's originals on each new send, not from an earlier outgoing copy.

```text
sender                recipient's session                 checkpoint
  | message                     |                             |
  |---------------------------->| check and reserve           |
  |                             |---------------------------->| queue
  |<--- not sent ---------------| discard on refusal          |
  |                             |              OR             |
  |<--- delivered --------------| publish on commit           |
  | request a reply if asked    | wake or hold as usual       |
```

An archive still makes a conversation read-only. After carrying attachments
and opening the recipient, check again under the same gate an archive
reserves. Include the conversation a private member is archived with.
A pool member belongs to the project instead. If the archive came first,
refuse the message. Once saving starts, the recipient holds off an archive
until it has either published or refused the message, even if the sender
leaves. Don't publish a running turn just to keep the gate.

Keep `AgentSession::accept_agent_message` as the only intake. For an
ordinary message, join the save order before checking the queue, current
path and any earlier window. A matching duplicate is already accepted.
Conflicting content under the same ID is still an error. This check isn't
a history of messages removed by edits.

For a new message, reserve one `PendingAgentInput` for the write. It
counts against editing and switching versions, not as an arrival. Add it
only to that checkpoint's `agent_inputs`. No turn, page or later save
can use it before commit. The store must update exactly one node. A
statement that updates none rolls back the checkpoint. The session owns
the write and publication together, even if the sender leaves. On refusal,
release the reservation and keep unrelated unsaved changes. On success,
put the saved input in the live queue without another admission check.
Disposal keeps it for recovery. Other work can proceed during the write.

An idle failed turn can take the message at once. Save that move too. If
this second save fails, report the save problem at the recipient. The
first checkpoint already holds the message. Never tell the sender to
resend it. Delivery means saved, not read, acted on or answered.

Keep assignment appends, automatic reports, requested replies and product
notices on their own admission paths. They have their own identities and
recovery rules. This doesn't change `jush agent send`, the runner, the
page protocol or the checkpoint format. Existing queues restore as before.

## Spike

With a real receiver and a refused transcript insert, an unrelated message
later exposed one copy to the model. A fresh send before that message
exposed two different IDs. Killing the process before allowing writes
exposed none.

Holding the write open in a session let the model see the request before
its rejection. Saving the queue first kept it out of that request. But
letting an edit start during the save let the queue commit, the live
admission fail and the edit replace the path. That's why the reservation
excludes edits and publication can't fail a second check. Dropping the
sender didn't cancel the write. Moving the message straight into a failed
turn cost two writes instead of one.

While an attachment was being copied, an archive could finish and the
message could still start a turn. Saving before waking opened another
such gap. During the first checkpoint, an idle main agent could be
archived and then run. A private member took the message but couldn't
start work after its parent was archived. A pool member still ran, as it
should.

Refusing the request for a reply still left a promise of an automatic
answer in the recipient's model input. This happened with both a main
agent sending a message and a member sending a new conversation's brief.

A test trigger that skipped the node update without raising an error
produced a successful send with neither a queued message nor a transcript
block. The product schema doesn't install that trigger.

## Prior art

[PostgreSQL][pg] can still reject a notification before commit. It signals
listeners after commit. Jush saves the message itself for recovery and
never combines identical requests. [Go's HTTP transport][go] distinguishes
writing nothing from losing a response to a request it can't replay.
Jush likewise doesn't infer rejection from a missing response.

[pg]: https://github.com/postgres/postgres/blob/REL_14_1/src/backend/commands/async.c#L927-L1048
[go]: https://github.com/golang/go/blob/go1.17.5/src/net/http/transport.go#L705-L725

## Alternatives

- **Retract the message on error.** Another request can already include it.
- **Deduplicate by content.** Two identical requests can both be intended.
- **Give every command a retry key.** That would require identifying the
  original send across invocations, edits and changes of assignment. A
  definite rejection needs no second receipt store.

## Open questions

None.
