//! `jush conversation history`: an agent finds and reads a transcript, its
//! own, another agent's of its conversation, or an agent's of another
//! conversation of the user, which keeps every block after compaction,
//! from the conversation's database.
//!
//! - `read` prints a range of blocks as plain text, each message and text whole
//!   and every other block as one line that names how to open it.
//! - `open` prints what such a line names, or saves an attachment under the
//!   scratch directory.
//! - `timing` prints where each turn's time went, from the times the blocks
//!   keep (`turn_timing.rs`), and `cost` what each turn's calls cost, from
//!   the usage ledger rows of its turn id (`cost_report.rs`); both page the
//!   turns alike.
//! - A search covers messages, incoming agent messages/reports/notices, texts
//!   and the commands' descriptions only.
//!   Thinking, scripts and command output are most of a transcript's text and
//!   would drown what was said.
//!
//! The commands reach no device, but for the one write of a saved attachment,
//! and read another conversation of the user's with `--conversation`.
//!
//! A block is named by its index in the agent's transcript, written bare: a word
//! that starts with `#` is a comment to a shell, so that every line the commands
//! print can be run as it stands.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};
use std::rc::{Rc, Weak};

use jush_agent_transcript::{agent_message_origin, duration, reports_text};
use jush_backend_database::search::{HistoryBound, HistoryQuery, SearchKind, occurrences, searchable_text};
use jush_backend_database::running::{self, Standing};
use jush_backend_database::tree::{self, Transcript};
use jush_backend_device_access::device_commands::conversation_of;
use jush_backend_device_access::{DeviceShard, root_of};
use jush_device_interface::{
    Call, GroupBuilder, Device as _, LeafBuilder, RpcError, RpcPort, TypedRpc, WhenExists, WriteOptions,
};
use jush_shared_types::{
    AgentMessageEvent, Block, CommandEnd, CommandId, DocumentSource, MediaSource, NodeId, ShellViewStatus, Timestamp,
    MessageComment, ToolCallBlock, ToolView, UserContentBlock, comments_content, is_blank,
    output::{self, Cell, Table},
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::organize::{failed, refused, verb};
use crate::usage::Labels;
use super::cost_report::{CostRows, call_costs, render_calls, render_turns, turn_costs};
use super::turn_timing::{Turn, TurnTiming, Turns, turn_of};
use crate::shard::Shard;

/// About how many characters a read prints, and a page of what `open`
/// prints of a text.
///
/// Bounded because what a read prints goes into the model's context window,
/// which the vendor limits.
const BUDGET: usize = 8_000;

/// How many blocks a read takes from the database at a time.
const BATCH: usize = 64;

const GROUP_SUMMARY: &str = "A transcript, which keeps every block, also what a compaction summarized: search it, read a range of it, open a command, a thinking block, a subagent's report or an attachment it names. Yours by default; --agent <n> takes another agent of this conversation, --conversation <id> an agent of another conversation of the user, its main agent unless --agent names one. \"You\" below is the agent read. A block is named by its index, such as 4213.";

const SEARCH_SUMMARY: &str = "Find your messages, your user's or parent's messages and steers, incoming agent messages, subagent reports and notices, your texts and the titles of the commands you ran that hold every word, or any with --any; a word matches anywhere in a text, in any language, case aside. The newest come first, five to a page, each a row with its index, who wrote it, when and its text cut around the words, which are marked **like this**, between rows of the message before and after it; stderr names the page and the search of the next. Thinking, scripts and command output are not searched. Filters narrow the search, so a common word does not bury what was asked: --from user keeps your user's or parent's messages and steers, --from agent your texts and commands (omit --from to include incoming agent messages, reports and notices); --after and --before keep what lies after or before a block, 4213, or a day, 2026-10-14, in the user's time zone, and both may be given; --oldest lists the oldest first. For example, search --from user --before 2026-10-15 README finds what the user asked of the README in the days before.";

const READ_SUMMARY: &str = "Print the transcript in a range of block indices, 4213..4260, 4213.. or ..4260: each message with its comments and each of your texts whole, every other block as one line saying what it is and how to open it, such as [4214 command: Run the tests · exit 0 · 3s]; thinking and context blocks are left out. With --from user only your user's or parent's messages are printed, with --from agent only your texts and command lines, as search --from counts them. A read stops at about 8,000 characters, at a block's end, and its last line says where to go on.";

const TIMING_SUMMARY: &str = "Print where the time of each turn that starts in a range of block indices went, 4213..4260, 4213.. or ..4260: one row per turn, by the index of its first block, with its time and how many requests it made, and the time of each part in milliseconds. preparing is Jush's own before a request left, waiting from a request leaving to its first output, thinking, text the model writing its answer, calls the model writing tool calls, tools the calls running, compacting, retrying a failed request and the wait after it, and other the time no part covers, so the parts add up to the turn; time two parts share counts once. Fifty turns a page; stderr names the next page.";

const COST_SUMMARY: &str = "Print what each turn that starts in a range of block indices cost, 4213..4260, 4213.. or ..4260: one row per turn, by the index of its first block, with its calls to the model's vendor, the prompt tokens of its first and last turn call, the tokens it sent uncached (input), wrote to the cache, read from it and the output, the share of the prompt the cache served, and the price in dollars at API prices, which a subscription's calls are priced at too and which is no bill; notes say why a call missed the cache, a compaction, a call not answered and the media made. --calls prints one row per call instead: its number among your turn calls, purpose, model, the subscription account that answered it, its tokens, price, how it ended and why it missed the cache. Fifty turns a page; stderr names the next page. `jush conversation cost` sums the whole conversation.";

const OPEN_SUMMARY: &str = "Print what a read names in one line, by its index: a command's script, exit code, duration and output, the output a page at a time as jush shell output pages it; a thinking block's text; a command report; a subagent's report; a compaction's summary. An attachment or an image of a message, such as 4213/a1, is saved under $JUSH_SCRATCH and its path printed, for jush file view or the ordinary tools. --page <n> takes the next page.";

/// Whose texts a search or a read keeps: the agent's user's or parent's,
/// or the agent's own.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Side {
    User,
    Agent,
}

impl Side {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
        }
    }
}

/// Which transcript a history command reads; none is the caller's own.
///
/// The commands' inputs flatten it, so they refuse unknown fields in their
/// schema alone: serde's `deny_unknown_fields` does not hold with `flatten`.
#[derive(Deserialize, JsonSchema)]
struct Target {
    /// An agent, by its number, of this conversation's tree or of the
    /// conversation `conversation` names
    agent: Option<u32>,
    /// Another conversation of the user, by its id; its main agent unless
    /// `agent` names another
    #[schemars(extend("patternDescription" = "a conversation's id, as jush conversation list shows it"))]
    conversation: Option<ConversationId>,
}

/// The input of `jush conversation history search`.
#[derive(Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct SearchArgs {
    /// The words to find
    #[schemars(length(min = 1))]
    words: Vec<String>,
    /// Find the texts that hold any of the words, not only every one
    any: Option<bool>,
    /// Keep the messages of your user or parent, user, or your own texts
    /// and commands, agent
    from: Option<Side>,
    /// Keep what lies after a block, such as 4213, or a day, such as
    /// 2026-10-14, in the user's time zone
    after: Option<String>,
    /// Keep what lies before a block, such as 4213, or a day, such as
    /// 2026-10-14, in the user's time zone
    before: Option<String>,
    /// List the oldest first
    oldest: Option<bool>,
    /// The page of hits, from 1
    #[schemars(range(min = 1))]
    page: Option<u64>,
    #[serde(flatten)]
    target: Target,
}

/// The input of `jush conversation history read`.
#[derive(Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct ReadArgs {
    /// The blocks to read, by index: 4213..4260, 4213.. or ..4260
    range: String,
    /// Print only the messages of your user or parent, user, or only your
    /// own texts and command lines, agent
    from: Option<Side>,
    #[serde(flatten)]
    target: Target,
}

/// The input of `jush conversation history timing`.
#[derive(Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct TimingArgs {
    /// The blocks whose turns to time, by index: 4213..4260, 4213.. or
    /// ..4260
    range: String,
    #[serde(flatten)]
    target: Target,
}

/// The input of `jush conversation history cost`.
#[derive(Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct CostArgs {
    /// The blocks whose turns to price, by index: 4213..4260, 4213.. or
    /// ..4260
    range: String,
    /// One row per call instead of one per turn
    calls: Option<bool>,
    #[serde(flatten)]
    target: Target,
}

/// The input of `jush conversation history open`.
#[derive(Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct OpenArgs {
    /// What to open, as a read names it: a block's index, such as 4214, or
    /// a message's attachment, such as 4213/a1
    item: String,
    /// The page to print, from 1
    #[schemars(range(min = 1))]
    page: Option<u64>,
    #[serde(flatten)]
    target: Target,
}

/// The `history` group of `jush conversation`, whose handlers read in
/// `shard`.
pub(crate) fn history_group(shard: Weak<Shard>) -> GroupBuilder {
    GroupBuilder::new("history", GROUP_SUMMARY)
        .leaf(
            LeafBuilder::rpc("search", SEARCH_SUMMARY)
                .input::<SearchArgs>()
                .positionals(["words"])
                .success_output("a table of the page's hits, each with the message before and after it; on stderr, the page and the search of the next page")
                .json_output::<Vec<SearchRow>>()
                .bind(TypedRpc::new(verb(shard.clone(), search))),
        )
        .leaf(
            LeafBuilder::rpc("read", READ_SUMMARY)
                .input::<ReadArgs>()
                .positionals(["range"])
                .success_output("the blocks of the range as plain text; when it stopped early, a last line \"Stopped at <index> · next: <the read that goes on>\"")
                .bind(TypedRpc::new(verb(shard.clone(), read))),
        )
        .leaf(
            LeafBuilder::rpc("timing", TIMING_SUMMARY)
                .input::<TimingArgs>()
                .positionals(["range"])
                .success_output("a table of the turns that start in the range, one row per turn; on stderr, the next page when more turns follow")
                .json_output::<Vec<TurnTiming>>()
                .bind(TypedRpc::new(verb(shard.clone(), timing))),
        )
        .leaf(
            LeafBuilder::rpc("cost", COST_SUMMARY)
                .input::<CostArgs>()
                .positionals(["range"])
                .success_output("a table of the turns that start in the range, one row per turn, or per call with --calls; on stderr, the next page when more turns follow")
                .json_output::<CostRows>()
                .bind(TypedRpc::new(verb(shard.clone(), cost))),
        )
        .leaf(
            LeafBuilder::rpc("open", OPEN_SUMMARY)
                .input::<OpenArgs>()
                .positionals(["item"])
                .success_output("what the item holds, or the path an attachment was saved to; when more pages follow, a last line naming the next")
                .bind(TypedRpc::new(verb(shard, open))),
        )
}

/// The transcript a call reads: its agent's, in its conversation, or the
/// one its target names.
struct Reader {
    conversation: ConversationId,
    node: NodeId,
    /// The agent's number, and the other conversation, as the call's target
    /// named them: each command a read prints repeats them.
    agent: Option<u32>,
    other: Option<ConversationId>,
    /// Whether the agent is the root of its own conversation (always true for
    /// both top-level and subagent conversations; false only for side questions).
    root: bool,
    zone: TimeZone,
    /// When the read started, which a running command's time counts to.
    now: Timestamp,
    /// How each command that a call left running stands now, as the blocks
    /// read so far name them: the call keeps only what it saw as it
    /// returned.
    commands: RefCell<HashMap<CommandId, Standing>>,
}

/// A target as the options that name it, each with the space before it.
fn flags(conversation: &Option<ConversationId>, agent: Option<u32>) -> String {
    let conversation = conversation.iter().map(|id| format!(" --conversation {id}"));
    conversation.chain(agent.map(|number| format!(" --agent {number}"))).collect()
}

impl Reader {
    async fn of<A>(shard: &Shard, call: &Call<A>, target: &Target) -> Result<Self, RpcError> {
        let here = conversation_of(&call.invocation)?;
        // A zone the user's page reported that this build does not know
        // shows the times in UTC rather than refusing the read.
        let zone = TimeZone::get(&call.invocation.context.locale.time_zone).unwrap_or(TimeZone::UTC);
        let no_transcript = || failed(format!("no transcript{}", flags(&target.conversation, target.agent)));
        let control = &shard.services().control;
        let (conversation, node) = match (&target.conversation, target.agent) {
            (None, None) => {
                let caller = call
                    .invocation
                    .caller
                    .as_ref()
                    .ok_or_else(|| failed("only an agent's command has a transcript to read"))?;
                (here, caller.node.clone())
            }
            (other, agent) => {
                let base_conversation = match other {
                    // Another user's conversation is none of the caller's.
                    Some(id) => match control.conversation(id.clone()).await.map_err(failed)? {
                        Some(record) if record.owner == *shard.user() => record.id,
                        _ => return Err(no_transcript()),
                    },
                    None => match agent {
                        Some(_) => match control.subagent_conversation(here.clone()).await.map_err(failed)? {
                            Some(sub) => sub.private_root.unwrap_or(here),
                            None => here,
                        },
                        None => here,
                    },
                };
                match agent {
                    None | Some(0) => {
                        let root = root_of(&base_conversation);
                        (base_conversation, root)
                    }
                    Some(number) => {
                        let lookup_root = match control
                            .subagent_conversation(base_conversation.clone())
                            .await
                            .map_err(failed)?
                        {
                            Some(sub) => sub.private_root.unwrap_or(base_conversation),
                            None => base_conversation,
                        };
                        let (sub, _) = control
                            .subagent_by_root_number(lookup_root, u64::from(number))
                            .await
                            .map_err(failed)?
                            .ok_or_else(no_transcript)?;
                        let root = root_of(&sub.conversation_id);
                        (sub.conversation_id, root)
                    }
                }
            }
        };
        Ok(Self {
            root: node == root_of(&conversation),
            node,
            conversation,
            agent: target.agent,
            other: target.conversation.clone(),
            zone,
            now: shard.services().clock.now(),
            commands: RefCell::new(HashMap::new()),
        })
    }

    /// The target for a command a read prints, with the space before it;
    /// none for the caller's own transcript.
    fn flags(&self) -> String {
        flags(&self.other, self.agent)
    }

    /// The agent's number in its conversation's tree, 0 for the main agent.
    async fn number(&self, shard: &Shard) -> Result<u64, RpcError> {
        if self.root {
            return Ok(0);
        }
        if let Some(agent) = self.agent {
            return Ok(u64::from(agent));
        }
        let node = self.node.clone();
        shard
            .services()
            .conversations
            .read(&self.conversation, move |connection| tree::agent_number(connection, &node))
            .await
            .map_err(failed)?
            .flatten()
            .ok_or_else(|| failed("the agent has no number in its conversation"))
    }

    /// Which transcript a read of another one is of, such as `agent 3 of
    /// this conversation`; none for the caller's own.
    fn name(&self) -> Option<String> {
        if self.other.is_none() && self.agent.is_none() {
            return None;
        }
        let number = self.agent.unwrap_or(0);
        Some(match &self.other {
            Some(conversation) => format!("agent {number} of conversation {conversation}"),
            None => format!("agent {number} of this conversation"),
        })
    }

    // A transcript can contain both human requests and assignments, in any role.
    fn author(&self, message: &jush_shared_types::UserBlock) -> &'static str {
        if self.root && !message.turn_id.is_dispatch() {
            "user"
        } else {
            "parent"
        }
    }

    /// The bound `text` names of a search, `after` or before it: a block's
    /// index, or a day in the user's time zone, which a search after it
    /// keeps from the next day's start on and before it up to its own
    /// start.
    fn bound(&self, text: &str, after: bool) -> Result<(When, HistoryBound), RpcError> {
        if let Some(at) = index(text) {
            return Ok((When::Index(at), HistoryBound::Index(at)));
        }
        let invalid = || refused(format!("{text}: a block's index, such as 4213, or a day, such as 2026-10-14"));
        let day: Date = text.parse().map_err(|_| invalid())?;
        let start = if after { day.tomorrow().map_err(|_| invalid())? } else { day };
        let moment = start.to_zoned(self.zone.clone()).map_err(|_| invalid())?.timestamp();
        Ok((When::Day(day), HistoryBound::Time(Timestamp::truncate(moment))))
    }

    /// A time as a read shows it: an instant in UTC, as every command
    /// prints one (`crates/shared-types/src/output.rs`).
    fn when(&self, time: Timestamp) -> String {
        output::instant(time)
    }

    /// The blocks `range` names of the transcript, and how many it has;
    /// fewer blocks than the range names when the transcript ends first.
    async fn blocks(
        &self,
        shard: &Shard,
        range: RangeInclusive<usize>,
    ) -> Result<(Vec<Block>, usize), RpcError> {
        let node = self.node.clone();
        let read = shard
            .services()
            .conversations
            .read(&self.conversation, move |connection| {
                let length = Transcript::Agent(node.clone()).length(connection)?.unwrap_or(0);
                let end = (*range.end() + 1).min(length);
                let start = (*range.start()).min(end);
                Ok((tree::agent_blocks(connection, &node, start..end)?, length))
            })
            .await
            .map_err(failed)?;
        Ok(read.unwrap_or_default())
    }

    /// Reads how each command the calls of `blocks` left running stands
    /// now, before their lines are printed.
    async fn stand(&self, shard: &Shard, blocks: &[Block]) -> Result<(), RpcError> {
        let unread: Vec<CommandId> = {
            let known = self.commands.borrow();
            blocks
                .iter()
                .filter_map(|block| match block {
                    Block::ToolCall(call) => match &call.view {
                        Some(ToolView::Shell(view))
                            if view.status == ShellViewStatus::Running && !known.contains_key(&view.command_id) =>
                        {
                            Some(view.command_id.clone())
                        }
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        };
        if unread.is_empty() {
            return Ok(());
        }
        let standings = shard
            .services()
            .conversations
            .read(&self.conversation, move |connection| running::standings(connection, &unread))
            .await
            .map_err(failed)?
            .unwrap_or_default();
        self.commands.borrow_mut().extend(standings);
        Ok(())
    }
}

impl Reader {
    /// The turn the latest block before `index` that names one named.
    async fn turn_before(&self, shard: &Shard, index: usize) -> Result<Option<String>, RpcError> {
        let mut end = index;
        while end > 0 {
            let start = end.saturating_sub(BATCH);
            let (blocks, _) = self.blocks(shard, start..=end - 1).await?;
            if let Some(turn) = blocks.iter().rev().find_map(turn_of) {
                return Ok(Some(turn.to_owned()));
            }
            end = start;
        }
        Ok(None)
    }
}

/// A bound of a search as its options name it again.
enum When {
    Index(usize),
    Day(Date),
}

impl std::fmt::Display for When {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Index(at) => write!(formatter, "{at}"),
            Self::Day(day) => write!(formatter, "{day}"),
        }
    }
}

/// How many hits a page of a search shows.
///
/// Bounded because a page goes into the model's context window.
const HITS_PER_PAGE: usize = 5;

/// How many blocks on each side of a hit a search reads to find the
/// messages before and after it.
///
/// Bounded because the messages go into the model's context window.
const AROUND: usize = 8;

/// The characters a hit shows of its own text, and of each message beside
/// it: about 600 in all.
///
/// Bounded because they go into the model's context window.
const HIT_CHARS: usize = 400;
const BESIDE_CHARS: usize = 100;

async fn search(shard: Rc<Shard>, call: Call<SearchArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let reader = Reader::of(&shard, &call, &call.args.target).await?;
    let mut words: Vec<String> = Vec::new();
    for word in call.args.words.iter().flat_map(|words| words.split_whitespace()) {
        if !words.iter().any(|seen| seen == word) {
            words.push(word.to_owned());
        }
    }
    if words.is_empty() {
        return Err(refused("no words to find"));
    }
    let any = call.args.any == Some(true);
    let oldest = call.args.oldest == Some(true);
    let after = call.args.after.as_deref().map(|text| reader.bound(text, true)).transpose()?;
    let before = call.args.before.as_deref().map(|text| reader.bound(text, false)).transpose()?;
    // The options as the search's lines name them again, but for the page.
    let mut options = Vec::new();
    if any {
        options.push("--any".to_owned());
    }
    if let Some(side) = call.args.from {
        options.push(format!("--from {}", side.as_str()));
    }
    if let Some((when, _)) = &after {
        options.push(format!("--after {when}"));
    }
    if let Some((when, _)) = &before {
        options.push(format!("--before {when}"));
    }
    if oldest {
        options.push("--oldest".to_owned());
    }
    let query = HistoryQuery {
        words: words.clone(),
        any,
        kinds: match call.args.from {
            None => Vec::new(),
            Some(Side::User) => vec![SearchKind::Message],
            Some(Side::Agent) => vec![SearchKind::Answer, SearchKind::Command],
        },
        after: after.map(|(_, bound)| bound),
        before: before.map(|(_, bound)| bound),
        oldest,
        limit: None,
    };
    let node = reader.node.clone();
    let agent = shard
        .services()
        .conversations
        .read(&reader.conversation, move |connection| tree::agent_number(connection, &node))
        .await
        .map_err(failed)?
        .flatten()
        .ok_or_else(|| failed("the transcript has no blocks yet"))?;
    let hits: Vec<usize> = shard
        .services()
        .search
        .find_in(shard.user(), &reader.conversation, agent, query)
        .await
        .map_err(failed)?
        .into_iter()
        .map(|found| found.position)
        .collect();
    let command = call.invocation.path.join(" ");
    let pages = hits.len().div_ceil(HITS_PER_PAGE).max(1);
    let page = usize::try_from(call.args.page.unwrap_or(1)).unwrap_or(usize::MAX);
    if page > pages {
        return Err(failed(format!("the search has {pages} pages")));
    }
    let mut rows = Vec::new();
    for &at in hits.iter().skip((page - 1) * HITS_PER_PAGE).take(HITS_PER_PAGE) {
        let (blocks, _) = reader.blocks(&shard, at.saturating_sub(AROUND)..=at + AROUND).await?;
        reader.stand(&shard, &blocks).await?;
        let first = at.saturating_sub(AROUND);
        let Some(hit) = blocks.get(at - first) else {
            // The transcript no longer holds it, as after an edit the
            // index has not caught up with.
            continue;
        };
        let Some((who, text)) = said(&reader, hit) else {
            continue;
        };
        let row = |index: usize, block: &Block, who: String, text: String, hit: bool| SearchRow {
            index,
            hit,
            author: who,
            created_at: block.created_at(),
            text,
        };
        let before = blocks[..at - first]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(offset, block)| Some((first + offset, block, said(&reader, block)?)));
        let after = blocks[at - first + 1..]
            .iter()
            .enumerate()
            .find_map(|(offset, block)| Some((at + 1 + offset, block, said(&reader, block)?)));
        if let Some((index, block, (who, text))) = before {
            rows.push(row(index, block, who, excerpt(&text, &words, Cut::Tail), false));
        }
        rows.push(row(at, hit, who, excerpt(&text, &words, Cut::AroundMatch), true));
        if let Some((index, block, (who, text))) = after {
            rows.push(row(index, block, who, excerpt(&text, &words, Cut::Head), false));
        }
    }
    if !hits.is_empty() {
        let mut note = reader.name().map_or_else(String::new, |name| format!("transcript of {name}; "));
        note.push_str(&format!("page {page} of {pages}"));
        if page < pages {
            // The options first, then `--`, so a word such as `--release` is
            // read as a word.
            let quoted: Vec<String> = words.iter().map(|word| shell_word(word)).collect();
            options.push(format!("--page {}", page + 1));
            note.push_str(&format!(
                "; next: jush conversation history search{} {} -- {}",
                reader.flags(),
                options.join(" "),
                quoted.join(" ")
            ));
        }
        port.stderr(output::note(&command, &note)).await?;
    }
    if call.invocation.json {
        let text = serde_json::to_string(&rows).map_err(failed)?;
        port.stdout(text + "\n").await?;
        return Ok(0);
    }
    let mut table = Table::new(["index", "hit", "author", "time", "text"]);
    for row in &rows {
        table.row::<Cell>([
            row.index.into(),
            row.hit.into(),
            row.author.as_str().into(),
            row.created_at.into(),
            row.text.as_str().into(),
        ]);
    }
    port.stdout(table.render()).await?;
    Ok(0)
}

/// A row of `jush conversation history search`: a hit, or the message
/// before or after it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SearchRow {
    /// The block's index.
    index: usize,
    /// Whether the block holds the words; the others are the messages
    /// beside it.
    hit: bool,
    /// `user`, `parent`, `agent`, `command`, or the sender of an incoming agent
    /// message (such as `agent 3`, `conversation <id> agent 0`, or `Jush`).
    author: String,
    created_at: Timestamp,
    /// Its text cut around the words, which are marked **like this**.
    text: String,
}

/// Who sent an incoming agent message, shared by search rows and read headers.
fn agent_message_sender(message: &jush_shared_types::AgentMessageBlock) -> String {
    match &message.message.sender {
        Some(sender) => match &sender.conversation {
            Some(conversation) => format!("conversation {} agent {}", conversation.id, sender.number),
            None => format!("agent {}", sender.number),
        },
        None => "Jush".to_owned(),
    }
}

/// Who wrote a block a search finds, and its text as a hit shows it: a
/// command's title with how it stands; none for a block a search does not
/// find.
fn said(reader: &Reader, block: &Block) -> Option<(String, String)> {
    let found = searchable_text(block)?;
    Some(match (found.kind, block) {
        (SearchKind::Message, Block::User(user)) => (reader.author(user).to_owned(), found.text),
        (SearchKind::Message, _) => ("user".to_owned(), found.text),
        (SearchKind::AgentMessage, Block::AgentMessage(message)) => (agent_message_sender(message), found.text),
        (SearchKind::AgentMessage, _) => return None,
        (SearchKind::Answer, _) => ("agent".to_owned(), found.text),
        (SearchKind::Command, Block::ToolCall(call)) => ("command".to_owned(), command(reader, call)?),
        (SearchKind::Command, _) => return None,
    })
}

/// Whose a block a read with `--from` prints is, as a search with `--from`
/// counts it: a message or a steer is the user's or parent's, a text or a
/// command the agent's; none for incoming agent messages or any other block.
fn side_of(block: &Block) -> Option<Side> {
    // A message of comments or attachments alone has no searchable text.
    match block {
        Block::User(_) | Block::Steer(_) => Some(Side::User),
        Block::Text(_) | Block::ToolCall(_) if searchable_text(block).is_some() => Some(Side::Agent),
        _ => None,
    }
}

/// Which part of a text a hit shows.
enum Cut {
    /// Around the first word it holds.
    AroundMatch,
    /// Its start.
    Head,
    /// Its end.
    Tail,
}

/// A text on one line, cut as `cut` says to its share of a hit, with an
/// ellipsis where it is cut and each of `words` marked.
fn excerpt(text: &str, words: &[String], cut: Cut) -> String {
    let characters: Vec<char> = text
        .chars()
        .map(|character| if character.is_whitespace() { ' ' } else { character })
        .collect();
    let found = occurrences(&characters, words);
    let length = characters.len();
    let (start, end) = match cut {
        Cut::AroundMatch => {
            let first = found.first().map_or(0, |&(start, _)| start);
            let start = first.saturating_sub(HIT_CHARS / 4);
            let end = (start + HIT_CHARS).min(length);
            (end.saturating_sub(HIT_CHARS).min(start), end)
        }
        Cut::Head => (0, BESIDE_CHARS.min(length)),
        Cut::Tail => (length.saturating_sub(BESIDE_CHARS), length),
    };
    let mut shown = String::new();
    if start > 0 {
        shown.push('…');
    }
    let mut position = start;
    for &(from, to) in found.iter().filter(|&&(from, to)| to > start && from < end) {
        let (from, to) = (from.max(start), to.min(end));
        shown.extend(&characters[position..from]);
        shown.push_str("**");
        shown.extend(&characters[from..to]);
        shown.push_str("**");
        position = to;
    }
    shown.extend(&characters[position..end]);
    if end < length {
        shown.push('…');
    }
    shown
}

/// A word as a shell reads it back: as it is when it holds no character a
/// shell treats specially, otherwise in single quotes.
pub(super) fn shell_word(word: &str) -> String {
    let plain = word
        .chars()
        .all(|character| character.is_alphanumeric() || "-_./:@+,%=".contains(character));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// A block index as the commands print it, or with the `#` a quoted one
/// may carry.
fn index(text: &str) -> Option<usize> {
    text.strip_prefix('#').unwrap_or(text).parse().ok()
}

/// The range a read names: `4213..4260`, `4213..` or `..4260`; the end is
/// included, and none means the transcript's end.
fn range(text: &str) -> Option<(usize, Option<usize>)> {
    let (from, to) = text.split_once("..")?;
    let from = if from.is_empty() { 0 } else { index(from)? };
    let to = if to.is_empty() { None } else { Some(index(to)?) };
    (to.is_none_or(|to| from <= to)).then_some((from, to))
}

async fn read(shard: Rc<Shard>, call: Call<ReadArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let reader = Reader::of(&shard, &call, &call.args.target).await?;
    let Some((from, to)) = range(&call.args.range) else {
        return Err(refused(format!(
            "{}: a range is <from>..<to>, <from>.. or ..<to>, block indices such as 4213..4260",
            call.args.range
        )));
    };
    let first_end = to.map_or(from + BATCH - 1, |to| to.min(from + BATCH - 1));
    let (mut blocks, length) = reader.blocks(&shard, from..=first_end).await?;
    reader.stand(&shard, &blocks).await?;
    if length == 0 {
        return Err(failed("the transcript has no blocks yet"));
    }
    if from >= length {
        return Err(failed(format!(
            "{from} is past the end: the transcript's last block is {}",
            length - 1
        )));
    }
    let end = to.map_or(length - 1, |to| to.min(length - 1));
    let from_side = call.args.from;
    let mut printed = Vec::new();
    let mut used = 0;
    let mut stopped = None;
    let mut cut = None;
    let mut at = from;
    'reading: loop {
        for block in &blocks {
            let kept = from_side.is_none_or(|side| side_of(block) == Some(side));
            if let Some(shown) = item(&reader, at, block).filter(|_| kept) {
                let text = shown.text();
                let cost = text.chars().count() + 1;
                if used + cost > BUDGET {
                    if printed.is_empty() {
                        // One block longer than a read: the first page
                        // `open` prints of it, and where the rest is.
                        let (first, pages) = shown.first_page();
                        printed.push(first);
                        cut = Some((at, pages));
                    } else {
                        stopped = Some(at - 1);
                    }
                    break 'reading;
                }
                used += cost;
                printed.push(text);
            }
            at += 1;
        }
        if blocks.is_empty() || at > end {
            break;
        }
        blocks = reader.blocks(&shard, at..=end.min(at + BATCH - 1)).await?.0;
        reader.stand(&shard, &blocks).await?;
    }
    if printed.is_empty() {
        printed.push(match from_side {
            None => format!("Nothing to show in {from}..{end}: thinking and context blocks only."),
            Some(Side::User) => format!("No input message in {from}..{end}."),
            Some(Side::Agent) => format!("No text or command of the agent in {from}..{end}."),
        });
    }
    if let Some(name) = reader.name() {
        printed.insert(0, format!("[transcript of {name}]"));
    }
    let option = from_side.map_or_else(String::new, |side| format!("--from {} ", side.as_str()));
    let next = |at: usize| match to {
        Some(_) => format!("jush conversation history read{} {option}{}..{end}", reader.flags(), at + 1),
        None => format!("jush conversation history read{} {option}{}..", reader.flags(), at + 1),
    };
    if let Some(at) = stopped {
        printed.push(format!("Stopped at {at} · next: {}", next(at)));
    }
    match cut {
        Some((at, pages)) if pages > 1 => {
            let mut line = format!("Cut {at} · rest: jush conversation history open {at}{} --page 2", reader.flags());
            if at < end {
                line.push_str(&format!(" · next: {}", next(at)));
            }
            printed.push(line);
        }
        Some((at, _)) if at < end => printed.push(format!("Stopped at {at} · next: {}", next(at))),
        _ => {}
    }
    port.stdout(printed.join("\n") + "\n").await?;
    Ok(0)
}

/// How many turns `timing` and `cost` print at a time.
///
/// Bounded because what it prints goes into the model's context window,
/// which the vendor limits.
const TURNS_PER_PAGE: usize = 50;

async fn timing(shard: Rc<Shard>, call: Call<TimingArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let reader = Reader::of(&shard, &call, &call.args.target).await?;
    let page = turn_page(&shard, &reader, &call.args.range).await?;
    let timings: Vec<TurnTiming> = page.turns.into_iter().map(|turn| turn.timing()).collect();
    let command = "jush conversation history timing";
    let mut notes = Vec::new();
    if let Some(name) = reader.name() {
        notes.push(format!("transcript of {name}"));
    }
    if timings.iter().any(|timing| timing.untimed) {
        notes.push("some blocks were written before the transcript kept their times, and their time counts as other".to_owned());
    }
    notes.extend(page.next.map(|next| format!("next: {command}{} {next}..{}", reader.flags(), page.rest)));
    if !notes.is_empty() {
        port.stderr(output::note(command, &notes.join("; "))).await?;
    }
    if call.invocation.json {
        let text = serde_json::to_string(&timings).map_err(failed)?;
        port.stdout(text + "\n").await?;
        return Ok(0);
    }
    let mut table = Table::new([
        "turn",
        "started",
        "time(ms)",
        "requests",
        "preparing(ms)",
        "waiting(ms)",
        "thinking(ms)",
        "text(ms)",
        "calls(ms)",
        "tools(ms)",
        "compacting(ms)",
        "retrying(ms)",
        "other(ms)",
    ]);
    for timing in &timings {
        table.row::<Cell>([
            timing.index.into(),
            timing.started_at.into(),
            timing.ms.into(),
            timing.requests.into(),
            timing.preparing_ms.into(),
            timing.waiting_ms.into(),
            timing.thinking_ms.into(),
            timing.text_ms.into(),
            timing.calls_ms.into(),
            timing.tools_ms.into(),
            timing.compacting_ms.into(),
            timing.retrying_ms.into(),
            timing.other_ms.into(),
        ]);
    }
    port.stdout(table.render()).await?;
    Ok(0)
}

async fn cost(shard: Rc<Shard>, call: Call<CostArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let reader = Reader::of(&shard, &call, &call.args.target).await?;
    let page = turn_page(&shard, &reader, &call.args.range).await?;
    let agent = reader.number(&shard).await?;
    let turns: Vec<(String, usize, Timestamp)> = page
        .turns
        .iter()
        .map(|turn| (turn.id().to_owned(), turn.index(), turn.started_at()))
        .collect();
    let ids = turns.iter().map(|(id, _, _)| id.clone()).collect();
    let calls = shard
        .services()
        .control
        .turn_calls(reader.conversation.clone(), agent, ids)
        .await
        .map_err(failed)?;
    let command = "jush conversation history cost";
    let mut notes = Vec::new();
    if let Some(name) = reader.name() {
        notes.push(format!("transcript of {name}"));
    }
    let by_call = call.args.calls == Some(true);
    let more = if by_call { " --calls" } else { "" };
    notes.extend(page.next.map(|next| format!("next: {command}{more}{} {next}..{}", reader.flags(), page.rest)));
    if !notes.is_empty() {
        port.stderr(output::note(command, &notes.join("; "))).await?;
    }
    let rows = if by_call {
        CostRows::Calls(call_costs(&turns, &calls, &Labels::of_calls(shard.services(), shard.user(), &calls).await))
    } else {
        CostRows::Turns(turn_costs(&turns, &calls))
    };
    let text = if call.invocation.json {
        serde_json::to_string(&rows).map_err(failed)? + "\n"
    } else {
        match &rows {
            CostRows::Calls(rows) => render_calls(rows),
            CostRows::Turns(rows) => render_turns(rows),
        }
    };
    port.stdout(text).await?;
    Ok(0)
}

/// The turns of a page of a history command that reads turns: those that
/// start in its range, each read to its end, which may lie after the
/// range's.
struct TurnPage {
    turns: Vec<Turn>,
    /// The index the next page starts at, when more turns start in the
    /// range.
    next: Option<usize>,
    /// The end of the next page's range as the command names it: the
    /// range's end, or nothing for a range open at its end.
    rest: String,
}

/// The page of the turns that start in `range` of `reader`'s transcript,
/// fifty at most.
async fn turn_page(shard: &Shard, reader: &Reader, range_text: &str) -> Result<TurnPage, RpcError> {
    let Some((from, to)) = range(range_text) else {
        return Err(refused(format!(
            "{range_text}: a range is <from>..<to>, <from>.. or ..<to>, block indices such as 4213..4260"
        )));
    };
    let first_end = to.map_or(from + BATCH - 1, |to| to.min(from + BATCH - 1));
    let (mut blocks, length) = reader.blocks(shard, from..=first_end).await?;
    if length == 0 {
        return Err(failed("the transcript has no blocks yet"));
    }
    if from >= length {
        return Err(failed(format!(
            "{from} is past the end: the transcript's last block is {}",
            length - 1
        )));
    }
    let end = to.map_or(length - 1, |to| to.min(length - 1));
    let mut turns = Turns::after(reader.turn_before(shard, from).await?);
    let mut next = None;
    let mut at = from;
    'reading: loop {
        for block in &blocks {
            let starts = turns.starts(block);
            if at > end && (starts || !turns.is_open()) {
                break 'reading;
            }
            if starts && turns.started() == TURNS_PER_PAGE {
                next = Some(at);
                break 'reading;
            }
            turns.add(at, block);
            at += 1;
        }
        if blocks.is_empty() || at >= length {
            break;
        }
        blocks = reader.blocks(shard, at..=(at + BATCH - 1).min(length - 1)).await?.0;
    }
    Ok(TurnPage {
        turns: turns.into_turns(),
        next,
        rest: to.map_or_else(String::new, |_| end.to_string()),
    })
}

/// How a read shows a block: the line that names it, and the text under it
/// of a message or an agent's text, which a read shows whole and `open`
/// a page at a time.
struct Shown {
    head: String,
    body: Option<String>,
}

impl Shown {
    fn line(head: String) -> Self {
        Self { head, body: None }
    }

    fn text(&self) -> String {
        match &self.body {
            Some(body) => format!("{}\n{body}", self.head),
            None => self.head.clone(),
        }
    }

    /// The block as far as a read shows one longer than itself, and how
    /// many pages `open` prints of it: the head and the first page of the
    /// text, as `open` prints it; a block of one line, its start.
    fn first_page(&self) -> (String, usize) {
        let Some(body) = &self.body else {
            let cut: String = self.head.chars().take(BUDGET).collect();
            return (format!("{cut}…"), 1);
        };
        let pages = text_pages(body);
        let first: String = body.chars().take(pages[0].end).collect();
        (format!("{}\n{first}…", self.head), pages.len())
    }
}

/// How a read shows the block at `at`: a message or a text whole, under a
/// line that names it; any other block as one line; none for thinking, the
/// blocks the runtime writes for the model alone, and usage.
fn item(reader: &Reader, at: usize, block: &Block) -> Option<Shown> {
    let line = |text: String| Some(Shown::line(text));
    match block {
        Block::User(_) | Block::Steer(_) => {
            let author = match block {
                Block::User(user) => reader.author(user),
                _ => "user",
            };
            let message = Message::of(block)?;
            Some(Shown {
                head: format!("[{at} {author} · {}]", reader.when(block.created_at())),
                body: Some(message.text(at)),
            })
        }
        Block::Wakeup(_) => line(format!(
            "[{at} command report: jush conversation history open {at}{}]", reader.flags()
        )),
        Block::Text(text) if !is_blank(&text.text) => Some(Shown {
            head: format!("[{at} agent · {}]", reader.when(text.created_at)),
            body: Some(text.text.clone()),
        }),
        Block::AgentMessage(message) => {
            let when = reader.when(message.created_at);
            let from = agent_message_sender(message);
            let kind = match &message.message.event {
                AgentMessageEvent::Completion { .. } => return line(report_line(at, message)),
                AgentMessageEvent::Message {} => "message",
                _ => "notice",
            };
            let body = if message.message.sender.as_ref().is_some_and(|sender| sender.conversation.is_some()) {
                format!("{}\n{}", agent_message_origin(&message.message), message.message.content)
            } else {
                message.message.content.clone()
            };
            Some(Shown { head: format!("[{at} {kind} from {from} · {when}]"), body: Some(body) })
        }
        Block::ToolCall(call) => line(call_line(reader, at, call)),
        Block::Resume(_) => line(format!("[{at} turn resumed]")),
        Block::Abort(_) => line(format!("[{at} stopped by the user]")),
        Block::Error(error) => line(format!("[{at} error: {}]", error.message)),
        Block::AccountSwitch(switch) => line(format!("[{at} account switched from {} to {}]", switch.from, switch.to)),
        Block::Clear(clear) => line(format!("[{at} context cleared by the user · {}]", reader.when(clear.created_at))),
        Block::CompactionBoundary(boundary) if let Some(range) = boundary.history => line(format!(
            "[{at} compacted without a summary: jush conversation history read{} {range}]",
            reader.flags()
        )),
        Block::CompactionBoundary(_) => line(format!(
            "[{at} summary of the earlier conversation: jush conversation history open {at}{}]",
            reader.flags()
        )),
        Block::Text(_)
        | Block::Thinking(_)
        | Block::Opaque(_)
        | Block::Context(_)
        | Block::ReasoningUpdate(_)
        | Block::Response(_)
        | Block::CompactionMarker(_) => None,
    }
}

/// What was sent, including a request made solely in comments. The runtime's
/// preamble is not part of the user's message.
struct Message<'a> {
    comments: &'a [MessageComment],
    content: &'a [UserContentBlock],
}

impl<'a> Message<'a> {
    fn of(block: &'a Block) -> Option<Self> {
        let (comments, content) = match block {
            Block::User(user) => (&user.comments, &user.content),
            Block::Steer(steer) => (&steer.comments, &steer.content),
            _ => return None,
        };
        Some(Self { comments, content })
    }

    fn text(&self, at: usize) -> String {
        let mut lines = Vec::new();
        for part in comments_content(self.comments).iter().chain(self.content) {
            match part {
                UserContentBlock::Text { text } => lines.push(text.clone()),
                UserContentBlock::Reference { reference } => lines.push(reference.clone()),
                _ => {}
            }
        }
        for (index, part) in self.files().enumerate() {
            lines.push(format!("[{at}/a{} {}]", index + 1, file_kind(&part)));
        }
        lines.join("\n")
    }

    /// Preserve the message's file numbers. A picture a comment quotes is
    /// a separate file, never a model view of the comment's first upload.
    fn files(&self) -> impl Iterator<Item = UserContentBlock> + '_ {
        uploads(self.content).chain(self.comments.iter().flat_map(|comment| {
            let picture = comment.picture.iter().map(|source| UserContentBlock::Image { source: source.clone() });
            picture.chain(uploads(&comment.content))
        }))
    }
}

/// A medium immediately before its attachment is the model's view of that file.
fn uploads(content: &[UserContentBlock]) -> impl Iterator<Item = UserContentBlock> + '_ {
    content.iter().enumerate().filter_map(|(index, part)| {
        let listed = match part {
            UserContentBlock::Attachment(_) => true,
            UserContentBlock::Image { .. }
            | UserContentBlock::Video { .. }
            | UserContentBlock::Audio { .. }
            | UserContentBlock::Document { .. } => !matches!(content.get(index + 1), Some(UserContentBlock::Attachment(_))),
            UserContentBlock::Text { .. } | UserContentBlock::Reference { .. } => false,
        };
        listed.then(|| part.clone())
    })
}

fn file_kind(part: &UserContentBlock) -> String {
    match part {
        UserContentBlock::Attachment(attachment) => format!("attachment: {}", attachment.name),
        UserContentBlock::Image { .. } => "image".to_owned(),
        UserContentBlock::Video { .. } => "video".to_owned(),
        UserContentBlock::Audio { .. } => "audio".to_owned(),
        UserContentBlock::Document { source: DocumentSource::Ref { file_name, .. } } => format!("PDF: {file_name}"),
        UserContentBlock::Text { .. } | UserContentBlock::Reference { .. } => unreachable!("not a file"),
    }
}

/// A call as one line: a command's title, how it stands and how long it
/// ran; any other tool by its name.
fn call_line(reader: &Reader, at: usize, call: &ToolCallBlock) -> String {
    match command(reader, call) {
        Some(command) => format!("[{at} command: {command}]"),
        None => format!("[{at} {} call]", call.tool_name),
    }
}

/// A command as a line names it: its title, how it stands now and how long
/// it ran, such as `Run the tests · exit 0 · 3s`; none for a call of another
/// tool.
fn command(reader: &Reader, call: &ToolCallBlock) -> Option<String> {
    let title = call.shell_command().map(|command| command.title);
    match (&call.view, title) {
        (Some(ToolView::Shell(view)), title) => {
            let title = title.unwrap_or_else(|| "a command".to_owned());
            let (state, ran) = match view.status {
                // The call returned while it ran: its records say how it
                // stands now.
                ShellViewStatus::Running => match reader.commands.borrow().get(&view.command_id) {
                    Some(Standing::Running { started }) => {
                        let ran = reader.now.as_millisecond() - started.as_millisecond();
                        ("running".to_owned(), Some(u64::try_from(ran).unwrap_or(0)))
                    }
                    // A row from before rows kept the start falls back on
                    // its call's, as the page's list of ended commands does.
                    Some(Standing::Ended { end, started, ended }) => {
                        let started = started.unwrap_or(call.created_at);
                        let ran = ended.as_millisecond() - started.as_millisecond();
                        (ending(end), Some(u64::try_from(ran).unwrap_or(0)))
                    }
                    Some(Standing::Unknown) | None => ("running when its call returned".to_owned(), None),
                },
                ShellViewStatus::Exited => match view.exit_code {
                    Some(code) => (format!("exit {code}"), Some(view.running_ms)),
                    None => ("exited".to_owned(), Some(view.running_ms)),
                },
                ShellViewStatus::Aborted => ("stopped".to_owned(), Some(view.running_ms)),
                ShellViewStatus::Lost => ("lost".to_owned(), Some(view.running_ms)),
            };
            Some(match ran {
                Some(ran) => format!("{title} · {state} · {}", duration(ran)),
                None => format!("{title} · {state}"),
            })
        }
        (Some(ToolView::RepeatedShell { .. }), Some(title)) => Some(format!("{title} · not run again")),
        _ => None,
    }
}

/// How a command's end reads in its line.
fn ending(end: &CommandEnd) -> String {
    match end {
        CommandEnd::Exited { exit_code } => format!("exit {exit_code}"),
        CommandEnd::Stopped => "stopped".to_owned(),
        CommandEnd::Lost { .. } => "lost".to_owned(),
        CommandEnd::Unrecorded => "ended".to_owned(),
    }
}

/// The notice of a subagent's end, or of another conversation's turn, as one
/// line: whose, and how it ended.
fn report_line(at: usize, message: &jush_shared_types::AgentMessageBlock) -> String {
    let who = match &message.message.sender {
        Some(sender) => match &sender.conversation {
            Some(conversation) => format!("a turn of conversation {}", conversation.id),
            None => format!("agent {} ({})", sender.number, sender.description),
        },
        None => "a subagent".to_owned(),
    };
    let AgentMessageEvent::Completion { outcome } = &message.message.event else {
        unreachable!("a notice of an end is a completion")
    };
    format!("[{at} end of {who} · {outcome}]")
}

/// What `open` names: a block, or a file of a message.
struct Item {
    at: usize,
    file: Option<usize>,
}

fn open_item(text: &str) -> Option<Item> {
    let (block, file) = match text.split_once('/') {
        Some((block, file)) => (block, Some(file.strip_prefix('a')?.parse().ok()?)),
        None => (text, None),
    };
    Some(Item { at: index(block)?, file })
}

async fn open(shard: Rc<Shard>, call: Call<OpenArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let reader = Reader::of(&shard, &call, &call.args.target).await?;
    let Some(named) = open_item(&call.args.item) else {
        return Err(refused(format!(
            "{}: an item is a block index, such as 4214, or a file of a message, such as 4213/a1",
            call.args.item
        )));
    };
    let page = call.args.page.unwrap_or(1);
    let at = named.at;
    let (mut blocks, length) = reader.blocks(&shard, at..=at).await?;
    reader.stand(&shard, &blocks).await?;
    let Some(block) = blocks.pop() else {
        return Err(failed(match length {
            0 => "the transcript has no blocks yet".to_owned(),
            length => format!("{at} is past the end: the transcript's last block is {}", length - 1),
        }));
    };
    if let Some(file) = named.file {
        let message = Message::of(&block)
            .ok_or_else(|| failed(format!("{at} is not a message, which has no files")))?;
        let Some(part) = file.checked_sub(1).and_then(|index| message.files().nth(index)) else {
            return Err(failed(format!("{at} has no file a{file}")));
        };
        let saved = save(&shard, &call, &format!("{at}-a{file}"), &part, &port.cancellation()).await?;
        port.stdout(format!("[{at}/a{file} {}] saved to {saved}\n", file_kind(&part)))
            .await?;
        return Ok(0);
    }
    let printed = match &block {
        Block::ToolCall(tool) => match (&tool.view, tool.shell_command().map(|command| command.script)) {
            (Some(ToolView::Shell(view)), Some(script)) => {
                // The script and the output are paged together, with room
                // on each page for the line that names the next.
                let (printed, pages) = shard
                    .agent()
                    .command_page(
                        &root_of(&reader.conversation),
                        &view.command_id,
                        &call_line(&reader, at, tool),
                        &script,
                        page,
                        NEXT_CHARS,
                    )
                    .await
                    .map_err(failed)?;
                printed + &next_line(&reader, at, page, pages)
            }
            (Some(ToolView::RepeatedShell { .. }), Some(script)) => {
                paged(&reader, &call_line(&reader, at, tool), &format!("$ {script}"), at, page)?
            }
            _ => return Err(failed(format!("{at} is a {} call, which has nothing to open", tool.tool_name))),
        },
        Block::Wakeup(wakeup) => {
            paged(&reader, &format!("[{at} command report]"), &reports_text(&wakeup.reports), at, page)?
        }
        Block::Thinking(thinking) => paged(&reader, &format!("[{at} thinking]"), &thinking.text, at, page)?,
        Block::AgentMessage(message) if matches!(message.message.event, AgentMessageEvent::Completion { .. }) => {
            paged(&reader, &report_line(at, message), &message.message.content, at, page)?
        }
        Block::CompactionBoundary(boundary) if boundary.history.is_none() => {
            paged(&reader, &format!("[{at} summary of the earlier conversation]"), &boundary.summary, at, page)?
        }
        block => match item(&reader, at, block) {
            Some(Shown { head, body: Some(body) }) => paged(&reader, &head, &body, at, page)?,
            _ => {
                return Err(failed(format!(
                    "a read shows all of {at}: jush conversation history read{} {at}..{at}",
                    reader.flags()
                )));
            }
        },
    };
    port.stdout(printed).await?;
    Ok(0)
}

/// The room a page of `open` leaves for its last line, which names the
/// next page.
///
/// Part of [`BUDGET`]: a page goes into the model's context window.
const NEXT_CHARS: usize = 100;

/// The room a page of `open` leaves for the line that names its block.
///
/// Part of [`BUDGET`]: a page goes into the model's context window.
const HEAD_CHARS: usize = 200;

/// The characters of `body` each page of `open` shows, under the line that names
/// the block and above the line that names the next page.
///
/// The one cut a read's cut block and `open`'s pages both follow, so every page a
/// line names exists. The size is the same for every block, since the head of one
/// block changes, as its time gains its year.
fn text_pages(body: &str) -> Vec<Range<usize>> {
    let size = BUDGET - HEAD_CHARS - NEXT_CHARS;
    let length = body.chars().count();
    (0..length.div_ceil(size).max(1))
        .map(|page| page * size..((page + 1) * size).min(length))
        .collect()
}

/// Page `page` of `text` under `head`, with the command for the next page
/// when one follows.
fn paged(reader: &Reader, head: &str, text: &str, at: usize, page: u64) -> Result<String, RpcError> {
    let pages = text_pages(text);
    let Some(range) = usize::try_from(page).ok().and_then(|page| pages.get(page - 1)) else {
        return Err(failed(format!("{at} has {} pages", pages.len())));
    };
    let body: String = text.chars().skip(range.start).take(range.len()).collect();
    let count = u64::try_from(pages.len()).unwrap_or(u64::MAX);
    Ok(format!("{head}\n{body}\n{}", next_line(reader, at, page, count)))
}

/// The line under page `page` of `pages` of what `open` prints of `at`,
/// which names the next page; nothing under the last.
fn next_line(reader: &Reader, at: usize, page: u64, pages: u64) -> String {
    if page >= pages {
        return String::new();
    }
    format!(
        "Page {page} of {pages} · next: jush conversation history open {at}{} --page {}\n",
        reader.flags(),
        page + 1
    )
}

/// Saves a message's file in the calling agent's scratch directory on the device
/// the calling job runs on, and answers the path.
///
/// The directory is inside the one the device's runner names
/// (`crates/runner-jobs/src/scratch.rs`). The file is named
/// `<name>-<file name>` or the first free name after it. A call stopped before
/// the file is written, `cancel`, writes nothing.
async fn save<A>(
    shard: &Shard,
    call: &Call<A>,
    name: &str,
    part: &UserContentBlock,
    cancel: &CancellationToken,
) -> Result<String, RpcError> {
    let (blob, file_name) = match part {
        UserContentBlock::Attachment(attachment) => (&attachment.sha256, attachment.name.clone()),
        UserContentBlock::Image { source: MediaSource::Ref { r#ref, media_type, .. } }
        | UserContentBlock::Video { source: MediaSource::Ref { r#ref, media_type, .. } }
        | UserContentBlock::Audio { source: MediaSource::Ref { r#ref, media_type, .. } } => {
            (r#ref, format!("file.{}", extension(media_type)))
        }
        UserContentBlock::Document { source: DocumentSource::Ref { r#ref, file_name, .. } } => (r#ref, file_name.clone()),
        UserContentBlock::Image { source: MediaSource::Url { url } }
        | UserContentBlock::Video { source: MediaSource::Url { url } }
        | UserContentBlock::Audio { source: MediaSource::Url { url } } => {
            return Err(failed(format!("the file is not stored; the model read it from {url}")));
        }
        UserContentBlock::Text { .. } | UserContentBlock::Reference { .. } => unreachable!("not a file"),
    };
    let invocation = &call.invocation;
    let devices: &dyn DeviceShard = shard;
    let blobs = devices.blobs();
    let size = blobs
        .head_size(blob)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the file's bytes are no longer stored"))?;
    let stream = jush_backend_device_access::attachment_commands::blob_offer_stream(
        blobs,
        blob.clone(),
    );
    let conversation = conversation_of(invocation)?;
    let device = DeviceId::try_from(invocation.device.as_str())
        .map_err(|_| failed(format!("{}: names no device", invocation.device)))?;
    let file = format!("{name}-{file_name}");
    devices
        .with_device(&conversation, Some(&device), cancel, async |admitted| {
            let identity = admitted.device.identity();
            if identity.scratch_root.is_empty() {
                return Err("the device has not named its scratch directory".to_owned());
            }
            // The directory the runner makes for the calling agent, named
            // as the job's command context names it, which its job made.
            let mut scratch = identity.paths.join(
                &identity.scratch_root,
                &jush_command_protocol::scratch_name(&invocation.context.conversation),
            );
            if let Some(folder) = invocation.context.caller.scratch_folder() {
                scratch = identity.paths.join(&scratch, &folder);
            }
            let options = WriteOptions { exists: WhenExists::Rename };
            let path = identity.paths.join(&scratch, &file);
            // The admission ends with a stopped call; one stopped since
            // writes nothing all the same.
            if cancel.is_cancelled() {
                return Err("the command was stopped".to_owned());
            }
            let written = admitted
                .device
                .download_stream(&path, size, stream, blob.as_str().to_owned(), options, None)
                .await
                .map_err(|error| error.message)?;
            Ok(identity.paths.join(&scratch, &written))
        })
        .await
        .map_err(failed)?
        .map_err(failed)
}

/// The usual extension of an image's or a video's media type.
fn extension(media_type: &str) -> &str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/svg+xml" => "svg",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        other => other.split('/').nth(1).unwrap_or("bin"),
    }
}
