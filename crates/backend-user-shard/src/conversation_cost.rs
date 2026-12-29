//! What a conversation's calls to model vendors cost, as `jush conversation
//! cost` reports it: read from the usage ledger, and summed by agent, model,
//! purpose and account.

use std::collections::BTreeMap;

use jush_core::Core;
use jush_core::usage::{EntryNames, Tally, sum_of};
use jush_core_store::StorageError;
use jush_core_store::usage::{LedgerCall, UsageScope, turn_hit_rate, window_ms};
use jush_plugin_conversations::protocol::{
    AccountRow, AgentRow, ConversationCost, CostAnswer, MediaRow, MissRow, ModelRow, OutcomeRow, PurposeRow, WindowCost,
};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::conversations::CostWindow;
use jush_web_api_protocol::ids::{ConversationId, CredentialId};
use jush_web_api_protocol::usage::CallSum;

use crate::list::ConversationList;

/// The windows a conversation's cost is summed over besides all of it, as
/// the context card offers them.
const WINDOWS: [CostWindow; 2] = [CostWindow::Day, CostWindow::Hour];

/// What `id`'s calls to model vendors cost, from the usage ledger; none for a
/// conversation the user does not have.
pub(crate) async fn cost(core: &Core, id: ConversationId) -> Result<Option<CostAnswer>, StorageError> {
    let Some(record) = core.store().conversation(id).await? else {
        return Ok(None);
    };
    let row = ConversationList::of(core).store().conversation(record.id.clone()).await?;
    let members = crate::list::pools::runtime(core).index.rooted(record.id.clone()).await?;
    let mut scope = UsageScope::default();
    scope.include(record.id.clone(), members.iter().map(|m| (m.conversation_id.clone(), m.number)).collect());
    let (calls, now) = core.store().conversation_calls(scope).await?;
    let profiles = members.into_iter().map(|member| (member.number, member.profile)).collect();
    let names = EntryNames::of_calls(core, &calls).await;
    Ok(Some(CostAnswer {
        unpriced: calls.iter().any(LedgerCall::unpriced),
        cost: report(record.id, row.and_then(|row| row.title), &calls, now, &profiles, &names),
    }))
}

/// The report of `calls`, the conversation's rows, as of `now`.
fn report(
    conversation: ConversationId,
    title: Option<String>,
    calls: &[LedgerCall],
    now: Timestamp,
    profiles: &BTreeMap<u64, Option<String>>,
    names: &EntryNames,
) -> ConversationCost {
    let sum = sum_of(calls);
    let windows = WINDOWS
        .iter()
        .map(|&window| WindowCost {
            window,
            sum: sum_of(calls.iter().filter(|call| call.ended_at.as_millisecond() > now.as_millisecond() - window_ms(window))),
        })
        .collect();
    let mut by_agent: BTreeMap<u64, Vec<&LedgerCall>> = BTreeMap::new();
    for call in calls {
        if let Some(agent) = call.agent {
            by_agent.entry(agent).or_default().push(call);
        }
    }
    let agents = by_agent
        .iter()
        .map(|(&agent, rows)| {
            let own = sum_of(rows.iter().copied());
            AgentRow {
                agent,
                profile: profiles.get(&agent).cloned().flatten(),
                share: own
                    .tokens
                    .price
                    .zip(sum.tokens.price)
                    .filter(|&(_, all)| all > 0.0)
                    .map(|(own, all)| own / all),
                hit_rate: turn_hit_rate(rows.iter().copied()),
                sum: own,
            }
        })
        .collect();
    let models = grouped(calls, |call| Some((call.model.clone(), call.provider.clone())))
        .into_iter()
        .map(|((model, provider), sum)| ModelRow {
            model,
            entry: names.entry(&provider),
            sum,
        })
        .collect();
    let purposes = grouped(calls, |call| call.purpose.clone())
        .into_iter()
        .map(|(purpose, sum)| PurposeRow { purpose, sum })
        .collect();
    let accounts = grouped(calls, |call| names.shown(call))
        .into_iter()
        .map(|((provider, account), sum)| {
            let key = Some((provider.clone(), account.clone()));
            let own = || calls.iter().filter(|call| names.shown(call) == key);
            AccountRow {
                entry: names.entry(&provider),
                account: names.account(&provider, account.as_ref()),
                sum,
                first_call_at: own().map(|call| call.started_at.unwrap_or(call.ended_at)).min().unwrap_or(now),
                last_call_at: own().map(|call| call.ended_at).max().unwrap_or(now),
            }
        })
        .collect();
    let account_switches = by_agent
        .values()
        .map(|rows| {
            // Only the accounts the user sees count, as the Accounts table
            // tells only those apart.
            let answered: Vec<CredentialId> = rows
                .iter()
                .filter(|call| call.call_number.is_some())
                .filter_map(|call| names.shown(call).and_then(|(_, account)| account))
                .collect();
            answered.windows(2).filter(|pair| pair[0] != pair[1]).count() as u64
        })
        .sum();
    let mut misses: Vec<MissRow> = Vec::new();
    for miss in calls.iter().filter_map(|call| call.miss) {
        match misses.iter_mut().find(|row| row.miss == miss) {
            Some(row) => row.calls += 1,
            None => misses.push(MissRow { miss, calls: 1 }),
        }
    }
    misses.sort_by(|a, b| b.calls.cmp(&a.calls));
    let not_answered = grouped(calls, |call| (call.outcome != "answered").then(|| call.outcome.clone()))
        .into_iter()
        .map(|(outcome, sum)| OutcomeRow { outcome, sum })
        .collect();
    ConversationCost {
        conversation,
        title,
        hit_rate: turn_hit_rate(calls),
        windows,
        agents,
        models,
        purposes,
        media: media(calls),
        accounts,
        account_switches,
        misses,
        not_answered,
        sum,
    }
}

/// The calls summed by the key `key` gives each, in the order each key was
/// first met; a call of no key is left out.
fn grouped<K: PartialEq>(calls: &[LedgerCall], key: impl Fn(&LedgerCall) -> Option<K>) -> Vec<(K, CallSum)> {
    let mut groups: Vec<(K, Tally)> = Vec::new();
    for call in calls {
        let Some(key) = key(call) else {
            continue;
        };
        match groups.iter_mut().find(|(kept, _)| *kept == key) {
            Some((_, tally)) => tally.add(call),
            None => {
                let mut tally = Tally::default();
                tally.add(call);
                groups.push((key, tally));
            }
        }
    }
    groups.into_iter().map(|(key, tally)| (key, tally.sum())).collect()
}

/// The media calls, by kind and by the currency the vendor named.
fn media(calls: &[LedgerCall]) -> Vec<MediaRow> {
    let mut rows: Vec<MediaRow> = Vec::new();
    for call in calls {
        let Some(kind) = call.media_kind() else {
            continue;
        };
        let currency = call.cost.map(|cost| cost.currency);
        let row = match rows.iter_mut().position(|row| row.kind == kind && row.currency == currency) {
            Some(at) => &mut rows[at],
            None => {
                rows.push(MediaRow {
                    kind: kind.to_owned(),
                    requests: 0,
                    answered: 0,
                    seconds: None,
                    vendor_cost: None,
                    currency,
                });
                rows.last_mut().expect("a row was pushed")
            }
        };
        row.requests += 1;
        row.answered += u64::from(call.outcome == "answered");
        if let Some(seconds) = call.media_seconds {
            row.seconds = Some(row.seconds.unwrap_or(0.0) + seconds);
        }
        if let Some(cost) = call.cost {
            row.vendor_cost = Some(row.vendor_cost.unwrap_or(0.0) + cost.amount);
        }
    }
    rows
}
