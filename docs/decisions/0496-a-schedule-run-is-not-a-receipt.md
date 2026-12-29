---
status: accepted
---

# A schedule run isn't a receipt

## Problem

A watch sees a new price. The scheduler records a run, but the conversation
hasn't received the message. Passing the row from the history list to
`acknowledge_run` makes a restart skip delivery. The conversation has no
price to read. A different mistake, leaving out the bounds of the local
day, lets the watch pass a daily limit.

The scheduler does neither today. The problem is that the storage interface
accepts both instructions. A new trigger shouldn't have to know how to
avoid them.

## Decision

Keep the existing triggers, limits and recovery behavior. A manual run
can still run a paused schedule. A change watch still records a baseline,
not a run, on its first observation.

```text
observation -> registration -> pending input -> check saved conversation
                                    |                     |
                                    | missing             | already there
                                    v                     |
                              enqueue -> save             |
                                           |              |
                                           +--> receipt <-+
                                                   |
                                        acknowledge this run
                                                   |
                                      settle from the saved path
```

- A watch computes a sample or an error without access to the shard. It
  cannot return a manual run. Registration takes the occurrence, not an
  optional day range. Use the observation time and the time zone read in
  the same transaction as the limit, not the caller's copy of the zone.
  Use the same local midnights for the limit preview and
  URL calls. A retry of the write reuses the observation, not the command.
- The control store returns `StoredRun` for display and `ActiveRun` for
  work. A history row can neither end a run nor acknowledge an input. A
  pending input keeps the run, target and opening message ID together.
  `RunReceipt` borrows the run it proves. Acknowledgment takes just that
  receipt, not a second run chosen by the caller.
- An existing receipt can be a saved queue entry, an opening or steer on
  any branch, or a withdrawal. Check before opening a device or deciding
  that a pause invalidates delivery. For a new delivery, the shard provides
  the live inbox: enqueue the message, release admission, then save the
  same session. Only a successful save yields the receipt. Retry a failed
  acknowledgment with the receipt, without enqueueing again. If the
  session closes first, go back to the saved conversation.
- A delivery can still fail or be skipped without a receipt. That's an
  end, not an acknowledgment. An answer can settle only a run that no
  longer awaits delivery. Only the selected path supplies that answer.
  Keep the existing rule for old runs that have no input ID.

This changes module interfaces, not the control or conversation schema,
the wire format or any visible state. It adds no read after a save and no
transaction across databases. The storage interface trusts the inbox to
report its own operations honestly. It doesn't prove that a model or an
external tool ran exactly once.

## Spike

With empty databases and one change, reopening without a receipt found
one input to deliver and no result to settle. A deliberate acknowledgment
from either the pending row or the history list reversed those counts. The
conversation still held neither the input nor an answer. Omitting the day
range admitted a second change under a limit of one and advanced the
baseline. Passing the range skipped the change and kept the baseline.
These were deliberate calls, not observed production failures.

A temporary watch calculation without the shard could still return a manual
occurrence. Restricting its result to the observation removed that option.
The scheduler that owns the watch still needs the live shard.

## Prior art

[Kafka Connect][connect] rejects offsets ahead of what the sink has
consumed. [Flink's Kafka consumer][flink] looks up the offsets of the
checkpoint that actually completed. Here there is no ordered offset: two
runs can share a turn, and a receipt can outlive a selected branch. Keep
the identity of the individual run, not a high-water mark.

[connect]: https://github.com/apache/kafka/blob/2.8.1/connect/runtime/src/main/java/org/apache/kafka/connect/runtime/WorkerSinkTask.java#L417-L433
[flink]: https://github.com/apache/flink/blob/release-1.14.0/flink-connectors/flink-connector-kafka/src/main/java/org/apache/flink/streaming/connectors/kafka/FlinkKafkaConsumerBase.java#L1085-L1111

## Alternatives

- **Acknowledge the pending row instead of a history row.** Both exist
  before the recipient has saved anything.
- **Look up the input again after every save.** Recovery already needs a
  read. A successful live save already supplies the other proof.
- **Wait for the answer before releasing the input.** A withdrawn message
  or an edited branch might never have one.

## Open questions

None.
