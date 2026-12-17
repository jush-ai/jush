---
status: proposed
---

# Settings shows what the user's calls used over a period, by account or model

Supersedes: nothing. `GET /usage` and `GET /usage/instance`, which no page
reads, are replaced by the report this record describes.

## Problem

Alex runs Jush with two Claude Code subscriptions and an OpenAI API key. At
the end of the month Alex asks three things: how much the month used, and
whether more than last month; whether each subscription was worth its fee,
that is, what its calls would have cost on the API; and what the API key
really spent. The context card answers for one conversation at a time.
Nothing answers for a day, a week or a month across all of them, though the
usage ledger holds every call with its time, account, model, counts and
price.

## Decision

Settings gains a Usage section, after Storage. It shows one period: three
figures, a chart of the period, and a table of its accounts or its models.

```text
┌ Usage ───────────────────────────────────────────────────────────┐
│ ‹  December 2026  ›                            ┌ D │ W │ M │ Y ┐ │
│                                                                  │
│ Equivalent API price      Tokens            Requests             │
│ $412.30                   138.2M            6,214                │
│                                                                  │
│                         ┌ Account │ Model ┐   ┌ Price │ Tokens ┐ │
│  $40 ┤        ▆                                                  │
│      │  ▂  ▅  █  ▃     ▇  ▆                                      │
│   $0 ┼──┴──┴──┴──┴──┴──┴──┴── … ──                               │
│       1  2  3  4  5  6  7  8      31                             │
│                                                                  │
│ ACCOUNT                               REQUESTS  TOKENS   PRICE   │
│ ■ alex@example.com  Claude Code  Subscription  3,904   96.1M  $301.20 ▇▇▇▇ │
│ ■ team@example.com  Claude Code  Subscription  1,820   38.4M   $88.04 ▇    │
│ ■ OpenAI            API key                      490    3.7M   $23.06 ▏    │
│                                                                  │
│ 12 requests to models without a price are not in the price.      │
└──────────────────────────────────────────────────────────────────┘
```

### The period

- **D, W, M and Y** choose a day, a week, a month or a year of the
  calendar, in the page's time zone, as Apple's Health app and Screen Time
  do. A week starts on the first day the page's locale gives. The section
  opens on the current month.
- **‹ and ›** step to the previous or next period of the same span. The
  title names the period: *Today*, *December 17, 2026*, *December 13 – 19*,
  *December 2026*, *2026*. › stops at the current period.
- **The chart's bars** are the period's hours for a day, its days for a
  week or a month, and its months for a year. The current period's bars
  after now are empty, so the axis does not move as the period fills.
- **The span** stays the user's choice in the browser, as the context
  card's range does. The period is the current one each time the section
  opens.

### The figures

- **Equivalent API price**: what the calls' tokens would cost on the
  vendors' APIs, plus the media priced in dollars, as the context card sums
  it. For a subscription it is the value its calls had, not its bill; for
  an API key it is what the key spent, to the vendor's rounding.
- **Tokens**: input, cache write, cache read and output together.
- **Requests**: every call to a vendor, a title's, a compaction's and a
  medium's included.

### Account or Model

One switch says what both the chart's stacks and the rows under it are:

- **Account**, the default: each subscription account, by its email and its
  entry, tagged *Subscription*; and each entry's API key, by the entry's
  name, tagged *API key*. A removed account keeps its row as *Removed
  account*, since its calls stay in the period. The accounts of an entry
  another user configures are that user's to see, as Settings keeps them:
  they are one row, by the entry's name, tagged *Subscription*.
- **Model**: each model, by its id, with its entry's name.
- **User**, a third choice for an administrator of an instance whose
  providers are shared: each user, by email. It counts every user's calls,
  so the figures above it do too; Account and Model count the
  administrator's own.

Each row has its requests, its tokens, its price and a bar of its share of
the largest row, largest first by price. Resting the pointer on a row's
tokens shows them by kind. The chart stacks the five rows of the largest
price and one *Other*, so each keeps a color a reader tells apart; six rows
are six stacks. Price or Tokens chooses what the bars and the share
measure. Resting the pointer on a bar, or a tap on a phone, shows that
bar's stacks at the top of the chart. A narrow page leaves the share's bar
out.

A note under the rows says what the price leaves out, when it leaves
anything: the requests to a model without a price, and the media priced in
another currency, summed per currency and never converted.

### Reading

The section reads the report when it opens and at each change of period or
switch. While the current period shows, it reads again once a minute, as
the context card reads its last hour. A read in flight keeps the last
report in place, so nothing on screen moves.

### The report

`GET /usage` answers the section, and replaces both routes of today:

```rust
/// `GET /usage?edges=…&split=account|model|user`: `edges` are the bars'
/// bounds as milliseconds since the epoch, comma-separated, ascending,
/// n + 1 for n bars.
pub enum UsageSplit { Account, Model, User }

pub struct UsageReport {
    pub totals: UsageFigures,
    /// By price, largest first; a row without a price after the others.
    pub rows: Vec<UsageRow>,
    /// Media cost in a currency other than dollars, per currency.
    pub other_currencies: Vec<Cost>,
}

pub struct UsageRow {
    pub key: UsageKey,
    pub figures: UsageFigures,
    /// One per bar: its tokens and its price.
    pub bars: Vec<UsageBar>,
}

/// The names resolved by the backend; each null once its thing is gone.
pub enum UsageKey {
    Account { provider_id: ProviderId, entry: Option<String>, account: UsageAccount },
    Model { provider_id: ProviderId, entry: Option<String>, model_id: String },
    User { user_id: UserId, email: Option<EmailAddress> },
}

pub enum UsageAccount { ApiKey, Subscription { label: Option<String> }, Shared }

pub struct UsageFigures {
    pub requests: u64,
    /// The context card's four counts and prices.
    pub totals: CostTotals,
    /// Requests the vendor counted that no price covers.
    pub unpriced_requests: u64,
}
```

- **The page owns the calendar.** It computes the bars' edges with `Intl`
  in its own time zone, so a day of 23 or 25 hours and a zone of half an
  hour come out right, and the backend knows no time zone. Every zone's
  offset is a multiple of 15 minutes, so every edge is a quarter hour of
  UTC; the backend refuses any other.
- **The backend sums the ledger's rows as it reads them.** It reads the
  period's rows of the user through `usage_ledger_user` (user, ended_at),
  only the columns a report needs, and adds each to its row and its bar
  with the sum that keeps a conversation's cost, so the section's prices
  are the card's. The User split reads each user's rows through the same
  index. Nothing new is stored and no index is added.
- **The names** come from one place for the report and for
  `jush conversation cost`, which move to `backend-user-shard`'s `usage`
  module, so both name an entry, an account and a shared entry's accounts
  alike.
- **A user reads only their own calls**; the User split is refused to
  anyone but an administrator of a shared instance.
- **`edges`** holds at most 367 instants, the most a leap year's days
  would need: the bound keeps a query string and an answer small.
- **An older page** reads `GET /usage` with no `edges` and is refused; no
  page read it before.

### Module boundaries

- `backend-database` (`usage.rs`): the period's read, beside the
  conversation's.
- `backend-user-shard` (`usage.rs`): the names of entries and accounts, and
  the report built from the read.
- `web-api-protocol` (`usage.rs`): the types above, replacing
  `UsageTotals`, `UsageGroup`, `InstanceUsage` and `UserUsage`.
- `backend-http` (`usage.rs`): the route.
- `web-ui`: `SettingsUsage.vue`, the section, and `UsageChart.vue`, the
  stacked bars; the report's types and the browser's choices in
  `usage.ts`, the period's arithmetic in `usage-period.ts`.
- `web`: `UsagePanel.vue`, the section's reads.
- `web-gallery`: the section with invented usage, for a member and an
  administrator, a bar's tip, a phone's width, a first read and a failed
  one.

## Spike

The time a year's report takes over 500,000 invented rows of one user,
about 1,400 calls a day, on an 8-core x86-64 machine:

| What ran | Year | Month |
| --- | --- | --- |
| The report's read in a development build, every column of a row | 7.8 s | 0.66 s |
| The same, only the columns a report needs, text borrowed | 4.0 s | 0.34 s |
| Optimized SQLite, the same rows and columns fetched by Python | 0.59 s | |
| Optimized SQLite, the rows summed in SQL | 0.08 s | |

A development build runs SQLite and the read unoptimized, so the first two
rows overstate a release's time; Python's fetch costs more per row than
Rust's. A release reads a year of such a ledger in well under a second
here, and a month, the section's default, in a twelfth of it. The report
therefore sums at read time and stores nothing; a machine several times
slower reads such a year in about a second. A release build on a small
machine was not measured.

## Prior art

- **LiteLLM**'s Usage page
  ([`ui/litellm-dashboard/src/app/(dashboard)/usage`](https://github.com/BerriAI/litellm/tree/main/ui/litellm-dashboard/src/app/(dashboard)/usage)):
  presets from Today to Year-to-date and a custom range, Month-to-date by
  default; four figures (spend, requests, tokens, average cost); daily bars
  stacked by model, the top eight and *Other*; a segmented control that
  groups by model, model group or provider, combined with a filter by team
  or key. It reads daily rollup tables keyed by UTC date
  (`proxy/db/db_spend_update_writer.py`), so a day is UTC's and no bar is an
  hour. Jush sums the raw rows in the page's time zone instead.
- **Langfuse**'s gateway analytics
  ([`web/src/features/ai-gateway`](https://github.com/langfuse/langfuse/tree/main/web/src/features/ai-gateway)):
  rolling presets from 1d to 1y, figures for cost, requests and tokens, and
  fixed top-20 breakdowns under one filter bar, computed from raw rows when
  read. Its alert that the cost excludes unpriced usage, with the number of
  requests (`fns/summarizeUnpricedUsage.ts`), is the note Jush shows.
- **Open WebUI**'s Usage section in Settings
  ([`src/lib/components/chat/Settings/Usage.svelte`](https://github.com/open-webui/open-webui/blob/main/src/lib/components/chat/Settings/Usage.svelte))
  buckets days in the user's own time zone (`models/chat_messages.py`) and
  shows tokens alone; its administrators' Analytics page stacks series by
  model, from 24 hours to all time, from raw rows. Jush puts the user's and
  the administrator's view in one section, the User split being the
  difference.
- **ccusage** ([`rust/crates/ccusage-core`](https://github.com/ryoppippi/ccusage/tree/main/rust))
  and **opencode**'s `stats`
  ([`packages/core/src/session/stats.ts`](https://github.com/sst/opencode/blob/dev/packages/core/src/session/stats.ts))
  group by day, week or month in the viewer's time zone, the zone named to
  the core, and list input, output, cache write, cache read and cost apart.
  ccusage warns that the cost excludes a model without a price.

None steps through calendar periods; Jush follows Health and Screen Time
there. None splits by subscription account, which Jush's ledger keeps, and
which answers whether a subscription was worth its fee.

## Alternatives

- **Splits by conversation, purpose or kind of token, and narrowing into a
  row.** They answer why one day cost so much, which is rarer than how much
  a month used; one conversation's card and `jush conversation cost`
  already answer it, by agent, purpose and kind.
- **Rolling windows, the last 7 or 30 days.** They answer "lately" and not
  "this month", which is how a subscription and a bill are counted. The
  context card's 1H and 1D are rolling because a conversation runs now.
- **A custom range with a date picker.** It needs a calendar control Jush
  does not have, and stepping D, W, M and Y covers the questions asked
  most: today, this week, this month, last month.
- **A daily rollup table.** It stores what the ledger already says, and
  is kept only if the spike shows the read too slow.
- **A comparison with the previous period.** ‹ shows it in one click.
- **The cache hit rate as a fourth figure.** It explains a conversation's
  price, where the card shows it; across a month it says little a user acts
  on.

## Open questions

None.
