---
status: accepted
---

# A stop keeps the command that authorized it

## Problem

A writer asks a researcher to stop. The command succeeds. If the same
invocation reaches the backend again, the researcher might already have
a new assignment. The caller needs the first answer, not a new decision
about whom to stop.

The existing command has a receipt. But deciding to stop a member and
remembering which command to answer both inspect the original request.
Adding another way to issue the same command can authorize a stop without
leaving a receipt. The stop then looks complete even to the compiler.

## Decision

Keep the stop and replay rules of 0477. Recognize the source once in
`Assignments::stop_rounds`. Resolve the scope, named targets and any
command together. For a command, keep the invocation with the caller and
the job authority read in this transaction. Use that authority to check
the target and that same invocation to record the outcome. Never classify
the request again after the stop.

```text
user batch ----> named members ---------------------> report to callers
command -------> named member + verified command ---> command receipt
                          |
                          +--> private descendants -> neither
```

Check membership, the current round and authority as before. Close the
named targets before the private descendants in the same transaction.
Only a command that actually stopped its named target can get a receipt.
A failed receipt write rolls back the whole stop. Commands without a
replay identity still have no receipt. Finishing the job still removes
its receipts. A new invocation is a new request. A receipt does not make
the runner resend a command after disconnecting. No stop waits for a
session or device inside the transaction.

This changes the division between storage and the assignment rules. The
rules still decide whether a scope is active and who can direct a member.
The transaction owns the connection between a checked job and a receipt.
No public operation, schema, wire format or user action changes.

## Spike

In a temporary build, adding a second command source required three
exhaustive matches to change. After those changes the new command stopped
the member without a report, as intended, but reopening the store found
no receipt for the command. Both original sources still worked. With a
single match, adding the same source alongside the existing command kept
the receipt without another change. Wrong rounds and repeated stops ended
nothing in either build. This was a deliberate extension, not an observed
failure of an existing command.

## Prior art

[HDFS][hdfs] keeps the retry entry across a delete and can [log the RPC
identity][edit] with the deletion. [Kafka][kafka] uses the producer state
returned by validation to update its records after an append. Here a job
can issue several commands. Use the job and invocation together, and
commit the receipt with the assignment changes in one database.

[hdfs]: https://github.com/apache/hadoop/blob/rel/release-3.3.1/hadoop-hdfs-project/hadoop-hdfs/src/main/java/org/apache/hadoop/hdfs/server/namenode/NameNodeRpcServer.java#L1125-L1142
[edit]: https://github.com/apache/hadoop/blob/rel/release-3.3.1/hadoop-hdfs-project/hadoop-hdfs/src/main/java/org/apache/hadoop/hdfs/server/namenode/FSEditLog.java#L1002-L1008
[kafka]: https://github.com/apache/kafka/blob/2.8.1/core/src/main/scala/kafka/log/Log.scala#L1301-L1330

## Alternatives

- **Pass just the invocation along with the job.** This fixes the missed
  write but still makes a new source choose its permission and reporting
  rules separately from its targets.
- **Recover the answer from the member's current state.** Another command
  might have stopped it, or someone might already have reopened it.

## Open questions

None.
