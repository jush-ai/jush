---
status: accepted
---

# An upgrade keeps the return address of work in progress

Supersedes in part: 0477 (A report belongs to the round that asked for it),
only the handling of assignments from before that decision.

## Problem

Alex gives an editor a second assignment. An upgrade preserves the work but
not the fact that Alex expects an answer. The editor finishes without telling
Alex. In a project with a workflow, Alex can also lose the right to give the
editor another assignment, even if nobody ever borrowed it.

The old database kept the last caller even when Alex opened the editor and
asked a question directly. It did not keep the caller's round or a history
of loans. Guessing can send a private answer to a former borrower.

## Decision

Before stopping the old server, check for unfinished assignments whose chain
of callers the upgrade cannot preserve, and for reports still in transit in
that format. If either exists, leave the old version serving. Ask the
operator to let the agents finish and report, then retry the upgrade. Check
again after shutdown before copying data. If work slipped in, restart the
old services. The control database enforces the same condition in its
migration transaction, including when the backend starts on its own. This is
not a general restriction on upgrading with agents running. It applies only
to the format that overwrote the caller.

For servers that crossed that boundary, the database checks the surviving
receipts once before the shards start. A receipt proves two different things:

- **Private parent.** Check the original tree's root and, when it belongs to
  that tree, the saved caller. A first-round completion addressed to one of
  them must name an earlier tool call in that recipient's own history. An
  ancestor could receive the result, but the call stayed with the parent.
  In the older, single-tree format, only the parent could receive a result
  or reopen the child. Its receipt names a node rather than a conversation
  and its origin refers to the child's output, not the parent's call. A
  first-round tree receipt still proves the parent when a later loan has
  overwritten the original call. Leave that call unknown.
- **Future reports.** A closed assignment needs its own receipt in the
  recorded caller's history and a matching call site. Outside a single
  tree, the first record of that call must fall between the receipts for
  the preceding and last rounds in that history. Otherwise the last receipt
  could name a previous loan. This can leave a genuine scheduled wake
  without an address until a new dispatch. Only a top-level caller needs no
  round of its own. Restore the address only for that last assignment or
  its immediate, already closed wake without an address. Do not cross a
  gap: the missing round could have been a direct question. Check the
  caller's current authority independently of the private parent.

Identify each receipt by its indexed completion ID, sender, round, recipient,
and event. Never infer a relationship from text, timestamps, or logs. Count
copies of the same message once. Reject conflicting messages. Read only the
candidate conversations, grouped by recipient. Commit the recovered links
and the completion of the check together in the control database. A failed
read leaves the check due without blocking unrelated members. An interrupted
check can run again. Do not change an active return address,
reopen any conversation, create or readdress a report, or replay a result.
A member without proof stays unclaimed. No page, runner or command changes.

## Spike

An isolated upgrade from the old control schema lost the second assignment's
report in a private tree and in a pool. It also lost a first assignment's
report when the caller was on its second. Restoring the return address alone
let the assignment report but did not let the private parent dispatch again.
The two links are independent. An old tree's supervisor checked the parent
on every reopen; its successor allowed an ancestor to receive the result.

In the old format a message to a running member could erase the fact that
Alex had opened it directly. Two completions then named the same old call.
Checking the last receipt alone sent the next wake's result to a former
borrower. Requiring a new call kept it private. A missing history at the
first start left its members alone until the next start could read it.

A simulated dispatch between the two upgrade checks restarted the old
services without taking a snapshot or switching versions. Repeated copies
of a receipt recovered the same parent as a single copy. Two different
messages under that key recovered none. Neither the check nor a second
startup queued a report. For 2,500 synthetic members, looking up receipts
and calls by block ID cut the first check from 9.5 seconds to less than a
second in a development build, even with the preceding round checked too.

## Prior art

- PostgreSQL's [upgrade checks](https://github.com/postgres/postgres/blob/REL_17_0/src/bin/pg_upgrade/check.c)
  refuse an upgrade with prepared transactions. Jush can carry assignments
  with provable return addresses across the change.
- Temporal [checks the initiating event and child](https://github.com/temporalio/temporal/blob/v1.12.0/service/history/historyEngine.go#L2023-L2036)
  before recording a result. Here an existing result is evidence for future
  work, not a request to run the recipient.

## Alternatives

- **Use the last caller as the parent.** That makes a loan permanent.
- **Use the root as the parent.** The root may have delegated through a child.
- **Retry delivery after the upgrade.** A silent close made no report, and
  a missing receipt does not prove that one was owed.

## Open questions

None.
