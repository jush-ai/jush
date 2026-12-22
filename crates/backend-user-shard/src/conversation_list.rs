//! What the server answers its conversations plugin
//! (`jush_plugin_conversations::ToServer`): the user's conversations and
//! projects as a list, a rename, a conversation an agent starts, and what a
//! conversation's calls cost.

use std::collections::{BTreeMap, HashMap};

use jush_conversation_lane_protocol::ClientContent;
use jush_core::Core;
use jush_core::conversation::creation::ToldPlugins;
use jush_core::conversation::search::{ListScope, search_records};
use jush_core::usage::{EntryNames, Tally, sum_of};
use jush_core_store::Selection;
use jush_core_store::conversation_index::{ConversationRecord, ConversationStart, Creation, RecordChange};
use jush_core_store::tree;
use jush_core_store::usage::{LedgerCall, turn_hit_rate, window_ms};
use jush_core_store::workspaces::WorkspaceRecord;
use jush_plugin_conversations::protocol::{
    AccountRow, AgentRow, ConversationCost, CostAnswer, Created, ListedConversation, ListedPage, ListedProject, MediaRow,
    MissRow, ModelRow, OutcomeRow, PurposeRow, ToServer, WindowCost,
};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::conversations::{ConversationTarget, CostWindow};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, CredentialId, ProjectId, WorkspaceId};
use jush_web_api_protocol::search::{RESULTS_MAX, SearchText};
use jush_web_api_protocol::usage::CallSum;
use serde::Serialize;
use serde_json::Value;

/// How many conversations a page of the list has.
const LISTED_PER_PAGE: usize = 20;

/// The windows a conversation's cost is summed over besides all of it, as
/// the context card offers them.
const WINDOWS: [CostWindow; 2] = [CostWindow::Day, CostWindow::Hour];

/// Answers `message` of the plugin of `core`'s user; a refusal says why in
/// the words the agent reads.
pub(crate) async fn answer(core: &Core, message: Value) -> Result<Value, String> {
    let message: ToServer = serde_json::from_value(message).map_err(|error| format!("the message does not read: {error}"))?;
    match message {
        ToServer::List { query, archived, page } => Ok(encode(list(core, query, archived, page).await?)),
        ToServer::Projects {} => Ok(encode(projects(core).await?)),
        ToServer::Rename { conversation, title } => {
            core.transition(&conversation, RecordChange::Title(title).into()).await.map_err(words)?;
            Ok(Value::Null)
        }
        ToServer::New { from, project, title, brief } => Ok(encode(new(core, from, project, title, brief).await?)),
        ToServer::Cost { conversation } => Ok(encode(cost(core, conversation).await?)),
    }
}

fn encode(answer: impl Serialize) -> Value {
    serde_json::to_value(answer).expect("an answer encodes as JSON")
}

fn words(error: impl ToString) -> String {
    error.to_string()
}

async fn list(core: &Core, query: Option<String>, archived: bool, page: u64) -> Result<ListedPage, String> {
    let scope = if archived { ListScope::Archived } else { ListScope::All };
    // Whether the app's Search stopped at its most: more may match.
    let mut capped = None;
    let mut records = match query {
        None => scope.load(core.store()).await.map_err(words)?,
        Some(query) => {
            let query = SearchText::try_from(query).map_err(words)?;
            let records = search_records(core.store(), &query, scope).await.map_err(words)?;
            capped = (records.len() >= RESULTS_MAX).then_some(RESULTS_MAX as u64);
            records
        }
    };
    scope.sort(&mut records);
    let pages = records.len().div_ceil(LISTED_PER_PAGE).max(1);
    let skipped = usize::try_from(page).unwrap_or(usize::MAX).saturating_sub(1).saturating_mul(LISTED_PER_PAGE);
    let mut projects: HashMap<ProjectId, Option<String>> = core
        .store()
        .projects()
        .await
        .map_err(words)?
        .into_iter()
        .map(|project| (project.id, Some(project.name)))
        .collect();
    let workspaces = core.store().workspaces().await.map_err(words)?;
    let mut conversations = Vec::with_capacity(LISTED_PER_PAGE);
    for record in records.into_iter().skip(skipped).take(LISTED_PER_PAGE) {
        let project = match &record.target {
            Selection::Project { project_id, .. } => match projects.get(project_id) {
                Some(name) => name.clone(),
                None => {
                    // An archived conversation keeps its project after the
                    // project is deleted from the sidebar; `project()` reads
                    // deleted rows too.
                    let name =
                        core.store().project(project_id.clone()).await.map_err(words)?.map(|project| project.name);
                    projects.insert(project_id.clone(), name.clone());
                    name
                }
            },
            _ => None,
        };
        conversations.push(ListedConversation {
            workspace: workspace_name(&workspaces, &record.workspace),
            project,
            status: core.conversation_status(&record.id).await,
            archived_at: record.archived_at,
            changed_at: record.updated_at,
            title: record.title,
            id: record.id,
        });
    }
    Ok(ListedPage { conversations, pages: pages as u64, capped })
}

async fn projects(core: &Core) -> Result<Vec<ListedProject>, String> {
    let kept = core.store().projects().await.map_err(words)?;
    let workspaces = core.store().workspaces().await.map_err(words)?;
    let mut projects = Vec::with_capacity(kept.len());
    for project in kept {
        projects.push(ListedProject {
            workspace: workspace_name(&workspaces, &project.workspace),
            device: core.device_name(&project.device).await,
            id: project.id.to_string(),
            name: project.name,
            directory: project.path,
        });
    }
    Ok(projects)
}

/// The name of the workspace `id` of `workspaces`, as Jush's commands say it.
fn workspace_name(workspaces: &[WorkspaceRecord], id: &WorkspaceId) -> String {
    workspaces
        .iter()
        .find(|workspace| workspace.id == *id)
        .map_or_else(|| id.to_string(), |workspace| workspace.shown_name().to_owned())
}

/// Creates a conversation of the user where `from` works, or in `project`,
/// titled `title`, or from `brief`, its first message to come.
async fn new(
    core: &Core,
    from: ConversationId,
    project: Option<ProjectId>,
    title: Option<String>,
    brief: String,
) -> Result<Created, String> {
    let store = core.store();
    let starting = store
        .conversation(from.clone())
        .await
        .map_err(words)?
        .ok_or("the starting conversation is gone")?;
    let (workspace, target) = match project {
        Some(id) => {
            let projects = store.projects().await.map_err(words)?;
            let project = projects
                .iter()
                .find(|project| project.id == id)
                .ok_or_else(|| format!("no project {id} (see `jush conversation projects`)"))?;
            (project.workspace.clone(), ConversationTarget::Project { project_id: id })
        }
        None => (starting.workspace.clone(), place_of(core, &starting).await?),
    };
    let start = ConversationStart {
        workspace,
        title: title.clone(),
        pinned: false,
        target,
        model: starting.model,
        browser_profile: starting.browser_profile,
        system_prompt: starting.system_prompt,
        commands: starting.commands,
        plugin_versions: starting.plugin_versions,
        context_limit: starting.context_limit,
    };
    let id = ConversationId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is a conversation's id");
    let told = ToldPlugins { started_by: Some(from), ..ToldPlugins::default() };
    let record = match core.create_started(id, start, told).await.map_err(words)? {
        Creation::Created(record) => record,
        created => return Err(format!("the conversation was not created: {created:?}")),
    };
    if title.is_some() {
        return Ok(Created { conversation: record.id, title });
    }
    // The title is the brief's start until one is generated; a failed write
    // of it leaves the placeholder, as for any first message.
    if let Err(error) = core.title_first_message(&record, &[ClientContent::Text { text: brief }]).await {
        tracing::warn!(event = "conversation.title_failed", conversation = %record.id, %error, "a started conversation was not titled");
    }
    let title = store.conversation(record.id.clone()).await.ok().flatten().and_then(|record| record.title);
    Ok(Created { conversation: record.id, title })
}

/// Where `starting` works, as a new conversation is to start there: its
/// device and directory, the worktree it works in included, and on the Cloud
/// its own directory, as a Fork keeps it.
async fn place_of(core: &Core, starting: &ConversationRecord) -> Result<ConversationTarget, String> {
    let resolved = core.device_core().resolve_target(starting).await.map_err(words)?;
    Ok(match &starting.target {
        Selection::Cloud { path: None } => ConversationTarget::Cloud {
            path: Some(resolved.path().to_owned()),
        },
        // A worktree is named by its directory, which selects it in its
        // project: the Cloud's as a Cloud directory.
        Selection::Project { device_id, worktree: Some(worktree), .. } => {
            let device = core.store().device(device_id.clone()).await.map_err(words)?;
            match device {
                Some(device) if device.kind == DeviceKind::Managed => ConversationTarget::Cloud {
                    path: Some(worktree.path.clone()),
                },
                _ => ConversationTarget::Device {
                    device_id: device_id.clone(),
                    path: worktree.path.clone(),
                },
            }
        }
        selection => selection.shown(&resolved),
    })
}

/// What `id`'s calls to model vendors cost, from the usage ledger; none for a
/// conversation the user does not have.
async fn cost(core: &Core, id: ConversationId) -> Result<Option<CostAnswer>, String> {
    let Some(record) = core.store().conversation(id).await.map_err(words)? else {
        return Ok(None);
    };
    let (calls, now) = core.store().conversation_calls(record.id.clone()).await.map_err(words)?;
    let profiles: BTreeMap<u64, Option<String>> = core
        .store()
        .databases()
        .read(&record.id, tree::subagents)
        .await
        .map_err(words)?
        .unwrap_or_default()
        .into_iter()
        .map(|subagent| (subagent.record.number, subagent.record.profile))
        .collect();
    let names = EntryNames::of_calls(core, &calls).await;
    Ok(Some(CostAnswer {
        unpriced: calls.iter().any(LedgerCall::unpriced),
        cost: report(record.id, record.title, &calls, now, &profiles, &names),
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
