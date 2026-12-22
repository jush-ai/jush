//! A conversation's cost as `jush conversation cost` prints it.
//!
//! Prices are the equivalent API price, the one the context card shows: what
//! the calls' tokens would cost on the vendors' APIs, a subscription's calls
//! included, which is no bill. A medium's call is priced at the vendor's own
//! cost when it is in dollars, as the card counts it, and its cost in any
//! currency is shown apart, never converted.

use jush_shared_types::output::{Cell, Fields, Table, dollars, percent};
use jush_web_api_protocol::conversations::CostWindow;
use jush_web_api_protocol::usage::CallSum;

use crate::protocol::ConversationCost;

/// The columns of a sum, after the row's own.
const SUM_COLUMNS: [&str; 6] = ["requests", "input", "cache write", "cache read", "output", "price ($)"];

fn sum_cells(sum: &CallSum) -> [Cell; 6] {
    let tokens = &sum.tokens;
    [
        sum.requests.into(),
        tokens.input_tokens.into(),
        tokens.cache_write_tokens.into(),
        tokens.cache_read_tokens.into(),
        tokens.output_tokens.into(),
        dollars(tokens.price),
    ]
}

fn table<const N: usize>(own: [&str; N], after: &[&str]) -> Table {
    Table::new(own.iter().chain(SUM_COLUMNS.iter()).chain(after.iter()))
}

pub(crate) fn render(report: &ConversationCost) -> String {
    let mut fields = Fields::new();
    fields
        .field("Conversation", report.conversation.as_str())
        .field("Title", report.title.as_deref())
        .field("Requests", report.sum.requests)
        .field("Price ($)", dollars(report.sum.tokens.price))
        .field("Cache hit (%)", percent(report.hit_rate));
    let mut windows = table(["window"], &[]);
    windows.row([Cell::from("all")].into_iter().chain(sum_cells(&report.sum)));
    for window in &report.windows {
        let name = match window.window {
            CostWindow::Day => "day",
            CostWindow::Hour => "hour",
        };
        windows.row([Cell::from(name)].into_iter().chain(sum_cells(&window.sum)));
    }
    fields.table("Windows", &windows);
    if !report.agents.is_empty() {
        let mut agents = table(["agent", "profile"], &["hit (%)", "share (%)"]);
        for agent in &report.agents {
            agents.row(
                [Cell::from(agent.agent), agent.profile.as_deref().into()]
                    .into_iter()
                    .chain(sum_cells(&agent.sum))
                    .chain([percent(agent.hit_rate), percent(agent.share)]),
            );
        }
        fields.table("Agents", &agents);
    }
    if !report.models.is_empty() {
        let mut models = table(["model", "entry"], &[]);
        for model in &report.models {
            models.row([Cell::from(&model.model), Cell::from(&model.entry)].into_iter().chain(sum_cells(&model.sum)));
        }
        fields.table("Models", &models);
    }
    if !report.purposes.is_empty() {
        let mut purposes = table(["purpose"], &[]);
        for purpose in &report.purposes {
            purposes.row([Cell::from(&purpose.purpose)].into_iter().chain(sum_cells(&purpose.sum)));
        }
        fields.table("Purposes", &purposes);
    }
    if !report.media.is_empty() {
        let mut media = Table::new(["kind", "requests", "answered", "made (s)", "vendor cost", "currency"]);
        for row in &report.media {
            media.row::<Cell>([
                (&row.kind).into(),
                row.requests.into(),
                row.answered.into(),
                row.seconds.map(|seconds| format!("{seconds:.1}")).into(),
                row.vendor_cost.map(|cost| format!("{cost:.4}")).into(),
                row.currency.map(|currency| currency.to_string()).into(),
            ]);
        }
        fields.table("Media", &media);
    }
    if !report.accounts.is_empty() {
        let mut accounts = table(["entry", "account"], &["first call", "last call"]);
        for row in &report.accounts {
            accounts.row(
                [Cell::from(&row.entry), row.account.as_deref().into()]
                    .into_iter()
                    .chain(sum_cells(&row.sum))
                    .chain([row.first_call_at.into(), row.last_call_at.into()]),
            );
        }
        fields.field("Account switches", report.account_switches).table("Accounts", &accounts);
    }
    if !report.misses.is_empty() {
        let mut misses = Table::new(["miss", "calls"]);
        for row in &report.misses {
            misses.row::<Cell>([row.miss.to_string().into(), row.calls.into()]);
        }
        fields.table("Cache misses", &misses);
    }
    if !report.not_answered.is_empty() {
        let mut outcomes = table(["outcome"], &[]);
        for row in &report.not_answered {
            outcomes.row([Cell::from(&row.outcome)].into_iter().chain(sum_cells(&row.sum)));
        }
        fields.table("Not answered", &outcomes);
    }
    fields.render()
}
