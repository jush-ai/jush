---
status: accepted
---

# Subscription usage follows the account in use

## Problem

Alex uses one Antigravity account all afternoon. Settings still shows the
morning's numbers until Alex clicks Refresh usage. A response from `agy`
reports no limits. Smart checks for old snapshots when it chooses an account,
not when a session keeps one. Manual never makes that choice.

A response can also tell only part of the story. Grok Build reports request
and token rates, not credits. A Claude Code event can report one limit and
leave the others alone. Codex can send limits inside a WebSocket message,
without new HTTP headers on a reused connection.

## Decision

Apply a response's report as it arrives, including the default account limits
in `codex.rate_limits`. A report of a different metered limit never replaces
those limits. Keep the report with the call. A usage read made separately is
not a report of that call.

Each subscription runtime follows the reports of its own call before the
ledger takes them. Check once at the answer, a usage refusal, or the end of
a run that hands over a batch of tools without an answer. In every rotation
mode, schedule a free background read for the account that served the call
unless the call reported a percentage for every known plan limit and credit
balance. No known window also calls for a read: an empty result need not be
permanent. Image limits and short-term request and token rates neither need
nor satisfy that read. Do not delay the reply or change account selection.

```rust
impl ProviderQuota {
    pub fn follow<'a>(&self, events: impl Stream<Item = ProviderEvent> + 'a) -> ProviderRun<'a>;
}

trait QuotaSnapshotStore {
    fn after_use(&self, reported: &[String]);
}

impl ProbeGate {
    pub async fn attempted_since(&self, since: Timestamp) -> bool;
}
```

The account's snapshot store coalesces outstanding work into one task. It
keeps the completion time of the latest use that needs a read. If another
probe started since that time, or a later response covered every window,
the task has nothing left to do.
Otherwise it runs the same routine probe as a reset, including the check for
removal or sign-out. During the account's wait it keeps the work until the
wait ends, even if the conversation ends first. A use during a read can
therefore get one more read. An empty result or failed attempt alone
schedules no retry. A new use can ask again even if a provider panicked.

The existing gate still allows one routine attempt per five minutes after
success and backs off on failure. The user's refresh still bypasses the
wait. An idle account has no new polling schedule. Opening a page makes no
request to the vendor. Pending work ends with the backend. The snapshot,
page updates, and runner protocol do not change.

## Spike

Reading the providers showed that a response can update a rate without
updating the balance. A snapshot's latest timestamp cannot establish that
all of its limits were read. Each window already keeps its request time.

With a paused clock, a short call read the account a second into a long
call. Comparing request start times missed the long call's use. Comparing
against its end kept the final read. A hundred simultaneous uses needed
one read. A local WebSocket server sent two distinct reports on the same
connection. The account and each call's events showed the new values.

## Prior art

- The Codex CLI [reads WebSocket events](https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/endpoint/responses_websocket.rs)
  and [separates metered limits](https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/rate_limits.rs).
  Jush tracks the same account windows as its usage endpoint.
- CodexBar's [refresh policy](https://github.com/steipete/CodexBar/blob/1f6da9bec44455288ddee5ef6f3617a803d8eb2a/Sources/AdaptiveRefreshCore/AdaptiveRefreshPolicyCore.swift)
  shortens the interval to at most five minutes during coding. Jush knows
  which account answered and what the answer reported, so it can stop after
  catching up instead of polling idle accounts.

## Alternatives

- Read at every account choice. A long session can keep its account for
  hours. Reading all accounts at every request would also put slow CLI
  starts in the path of a reply.
- Drop a read during the wait. The last use before a break could be missing
  until the next reset.

## Open questions

None.
