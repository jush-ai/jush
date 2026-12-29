---
status: accepted
---

# An agent sees what is left of each account's limits

## Problem

Alex has two Claude Code accounts, a Codex account and a Grok Build one, and
asks an agent to split a long job among them so that none runs out. Settings ›
Providers shows each account's limits, such as *5-hour limit, 82% used*, but
the agent cannot read them: `jush providers accounts list` prints the names of
one entry's accounts. The agent asks Alex to read the numbers out, or starts
the job on an account that stops an hour later.

## Decision

`jush providers accounts list` lists the accounts of every subscription, one
row per account, with what is left of its limits:

```text
ID      ENTRY        ACCOUNT           ACTIVE  CONNECTS THROUGH  PLAN  LEFT
cred-1  Claude Code  alex@example.com  yes     server            Max   5h 18% (resets 2026-03-04T15:00:00Z), 7d Fable 19% (resets 2026-03-09T08:00:00Z)
cred-2  Claude Code  sam@example.com   no      server            Pro   5h 100% (reset 2026-03-04T11:00:00Z), 7d 60% (as of 2026-03-04T09:12:40Z, resets 2026-03-08T08:00:00Z)
cred-3  Grok Build   alex@example.com  yes     -                 Pro   30d credits 40% (resets 2026-04-01T00:00:00Z)
```

- **Which accounts.** Those of every subscription entry the user configures,
  but for the entries turned off in the model menu. `jush providers accounts
  list 'Claude Code' Codex` lists those of the entries named, turned off or
  not; until now it took one entry and required it. A user who only infers
  with a shared entry sees none of its accounts, as in Settings.
- **What is left, not what is used**, since that is what a choice between
  accounts needs. The numbers are Settings' own: *82% used* there is 18% here.
  A limit whose reset has passed since the vendor's report is whole again, as
  Settings and the account rotation count it.
- **A limit is named by its period and what it is for**, `7d Fable`, not by the
  page's words, which are in the user's language.
- **Rates and caps are left out of the row**, since nothing of them is left
  over: a rate of requests a minute, or the most that on-demand use may take.
  `--json` has them, with the amounts and when the vendor reported each limit.
- **The numbers are fresh.** An account with a limit reported more than five
  minutes ago is read again first, all accounts at once, by the same probe
  Smart rotation runs before it chooses an account, under the same wait (0341,
  An account's usage is read one probe at a time, and less often after a
  failure). Smart looks at an account's newest report alone; an answer can
  report one limit and leave another as it was, which a list that shows both
  must not. So an agent that asks
  in a loop reads no vendor more often than every five minutes, and spends no
  inference. The list waits for the vendors, some seconds as a rule and a
  minute at most.
- **A number that is not fresh says so.** `as of` gives the time of a report
  that could not be read again, and of an image limit, which only an image's
  answer reports. A warning on stderr says why an account was not read, in the
  vendor's words when it refused, on one line of at most 300 characters. The
  other accounts show theirs. A machine of an account's own that is stopped is
  not started for it.
- **An account its vendor signed out** says `signed out` in place of its
  limits, which no request can use.
- `accounts activate` and `accounts order` answer with the same table without
  `LEFT`: they read no vendor, and an old number there would pass for a new
  one.
- **`LEFT` holds several values**, against the rule that a cell holds one
  (`crates/shared-types/src/output.rs`), which now names the exception. A
  `show` of one account would keep the rule, and cost a call for each account
  the agent compares.

The line in the system prompt that tells an agent of `jush providers` names
the limits too. Nothing stored changes, and Settings changes nothing.

The design to build from:

```rust
// crates/backend-user-shard/src/shard/provider_commands.rs
struct ListedAccount {
    // id, label, active and connects_through as today, and:
    entry_id: String,
    entry: String,
    signed_out: bool,
    plan: Option<String>,
    /// Absent from the answers of `activate` and `order`.
    limits: Option<Vec<AccountLimit>>,
}

struct AccountLimit {
    kind: QuotaKind,
    period_seconds: Option<u64>,
    scope: Option<QuotaScope>,
    left_percent: Option<u8>,
    /// Amounts in `unit`, when the vendor reports them.
    left: Option<f64>,
    limit: Option<f64>,
    unit: Option<QuotaUnit>,
    resets_at: Option<Timestamp>,
    read_at: Option<Timestamp>,
}

// crates/provider-registry/src/rotation.rs
pub struct Candidate {
    // ...as today, and:
    /// Why its old snapshot was not read again, when a reader asked for that.
    pub unread: Option<QuotaError>,
}

pub enum ReadAgain {
    None,
    /// Those whose snapshot is old, for a choice under Smart.
    Old,
    /// Those with any old limit too, for a reader who is shown each limit.
    OldLimits,
}

// crates/provider-common/src/quota.rs
pub enum QuotaError {
    // ...as today, but for:
    Waiting { until: Timestamp, failed: Option<Box<QuotaError>> },
}
```

The command reads the accounts through `ProviderRegistry::candidates(entry,
ReadAgain::OldLimits)`, which reads old snapshots again before a choice under
rotation, and which now says why it could not.

## Spike

None. The snapshots, the probe and its wait exist.

## Prior art

[CodexBar's command line](https://github.com/steipete/CodexBar/blob/main/docs/cli.md)
prints the usage of several providers from one command, as text or JSON, reads
them concurrently, and lets no provider that fails stop the others. It reads at
each call; Jush holds a report for five minutes, since its agents, unlike a
person, may ask many times in a minute.

## Alternatives

- A command of its own, `jush providers quota`, with a row per limit. It was
  built first: an account came back in every one of its limits' rows, its
  columns named the parts of a limit rather than an account's facts, and it
  stood beside the group that lists accounts.
- The kept report without reading, and an option that reads: an account Alex
  also uses outside Jush would show an old number, and an agent that did not
  know the option would trust it.
- The limits in the system prompt: they change with every answer, and would
  break the prompt cache each time.

## Open questions

Some vendors report a plan's use to an API key, such as MiniMax to the key of
its Token Plan. Jush reads none of them today, in Settings either. That is a
change of its own.
