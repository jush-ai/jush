---
status: accepted
---

# A report address can't release the wait

## Problem

A researcher sends a result to a writer. The writer's saved queue holds
it, but the transcript doesn't yet. On restart the outstanding report can
be the only reason to open the writer. Deleting the report now can leave
the result in a queue nobody reads.

The delivery code waits for the saved block. The storage operation that
clears the report, however, takes just its address. A close and a startup
scan both have that address before anyone has received the result.

## Decision

Keep the return address and delivery rules of 0477. Change who can release
the wait. An address can look up a report, not settle it. The lookup binds
the original recipient, round, message and dispatch site to the report.
Only the following checks can justify removing it:

- The recipient's saved transcript contains the report. Compare the
  message before treating an existing queue entry or block as the same
  input. A conflicting message isn't a receipt.
- The control store finds that the original recipient is no longer eligible.
  Never choose a replacement.
- The live recipient, holding the selected path, can't find the dispatch
  that requested this report. Check the report's own site, not one supplied
  by the caller. No recorded site means there is no branch check to fail.

Check the saved input first. Only an absent input can be retired for
an edited dispatch. An edited path can't erase a queued input or hide a
conflict.

Check for a receipt, check the receiving round and admit or retire the
report in one operation under the recipient's turn. Open the live tree
only when needed. Retire an edited dispatch while its path is still held.
Never return a decision to cancel or an unchecked invitation to admit.
The transactions that stop a round, change scope or delete a conversation
still cancel their own obligations.

```text
                      saved block -------------------------> settle
                     /                                         ^
address -> look up -> queued -------> wait for saved block ----+
                     \                     ^
                      missing -> accept ---+   or retire a stale address
```

The shard still owns admission, opening a tree, carrying attachments,
waiting for the session and retrying failures. Storage owns the evidence
for clearing a report. Trust the live recipient to check its own path and
admit the specified message. A queued input or a successful admission is
permission to wait for that block, not proof that the block exists. Drop
both the assignment and path holds before the wait. The wait keeps the
message fields and the content store's digest of the answer, not another
copy of the text. Check both against the saved block on the existing final
read. Keep the same rule for old receipts without a dispatch site. Neither
confirmation nor cancellation takes a second address. A shutdown or failed
save leaves recovery its work.

An automatic report isn't a requested reply or a schedule input. Keep
those protocols separate. No schema, wire format or user action changes.

## Spike

With empty stores, closing an assignment produced an addressed report.
Deliberately passing the address to the old acknowledgment operation
cleared the obligation even before preparation, with no input, with only
a queued input, and with different content under the same message ID.
Reopening the stores confirmed each deletion. The real sender didn't
make those calls. A matching saved block and an archived recipient also
allowed deletion, for different, legitimate reasons.

A first version let callers check the branch before looking for a receipt.
Passing a missing site retired a queued report and one with a conflicting
block. Returning the result of that check closed the shortcut but let a
caller use it later. In a deliberate interleaving, a stale branch decision
cleared a report after another attempt had queued it. After a stop and
reopen, a stale admission called the attachment or failure handler on the
new assignment. Substituting a different body under the same ID after a
queue check also passed an ID-only final check. These were interface
experiments, not failures observed in the running sender.

## Prior art

[RabbitMQ][rabbit] looks up delivery tags in the channel's outstanding
messages and rejects an unknown tag. [NATS JetStream][nats] distinguishes
termination from acknowledgment even when both suppress redelivery.
Here a known address isn't enough: the application owns both ends of the
handoff and can check the written input or the reason to retire it.

[rabbit]: https://github.com/rabbitmq/rabbitmq-server/blob/v3.9.10/deps/rabbit/src/rabbit_channel.erl#L2023-L2049
[nats]: https://github.com/nats-io/nats-server/blob/v2.6.6/server/consumer.go#L1491-L1509

## Alternatives

- **Treat a durable queue as final.** Recovery still needs to open the
  recipient and let it take the message.
- **Require a saved block even for cancellation.** A report for an edited
  away call would keep its caller waiting forever.
- **Let the caller give a reason for deletion.** A reason chosen from a
  list is no more evidence than an address.

## Open questions

None.
