//! A project's workflows: the format of `.jush/workflows/<id>.yaml`, the one
//! parser that reads it, and the help that teaches the format.
//!
//! They are kept together so they never disagree. The help is the only place
//! the format is written, since no skill or prompt teaches it: a model asked to
//! write a workflow reads `jush agent workflows --help` and checks its file
//! with `jush agent workflows check`, which uses this parser.
//!
//! A workflow's name is a menu item's in the composer's Workflow menu, so it
//! names the way of working and never the task at hand. `check` warns of one
//! that is not, and the workflow works whatever its name.

use jush_shared_types::{
    BoardAutoStamp, BoardColumn, BoardColumnType, BoardDatetimeDisplay, BoardEnumOption,
    BoardSchema, BoardTone, ContextChoice,
};
use garde::Validate;
use serde::Deserialize;

/// Where a project keeps its workflows, under the nearest directory from
/// the project's directory up to the repository's root that has it.
pub const WORKFLOWS_DIRECTORY: [&str; 2] = [".jush", "workflows"];

/// The extension of a workflow file; the file's name without it is the
/// workflow's id.
pub const WORKFLOW_EXTENSION: &str = ".yaml";

/// The longest workflow file read, in bytes: a file is read whole into memory
/// from a device, whose files have no bound of their own.
pub const WORKFLOW_FILE_MAX_BYTES: u64 = 1024 * 1024;

/// What a menu item's name does not hold: colons, plus signs and brackets,
/// ASCII and full-width, which mark a task's title rather than the name of
/// a way of working; `check` warns of them.
const MENU_NAME_MARKS: &[char] = &[
    ':', '：', '+', '＋', '(', ')', '[', ']', '{', '}', '<', '>', '（', '）', '［', '］',
    '｛', '｝', '＜', '＞', '【', '】', '「', '」', '『', '』', '《', '》', '〈', '〉', '〔', '〕',
];

/// The help of `jush agent workflows`: where workflow files live, each
/// field, and a whole example (`crates/backend-user-shard/src/conversation/workflows.rs`).
pub const WORKFLOWS_HELP: &str = r#"A workflow is a group of subagent profiles with instructions on how to split the work between them, kept in the project's repository so a team shares it. The user picks one for a conversation in the composer's Workflow menu, or lets an agent pick one with jush agent workflows use; nothing applies until one is picked. With a workflow picked, the conversation spawns its profiles and the user's own from Settings > Subagents, unless user_profiles turns the user's off, and its instructions and profiles reach the agent leading the conversation with the project's instructions.

Where: .jush/workflows/<id>.yaml in the nearest directory, from the project's directory up to the git repository's root, that has a .jush/workflows/ directory. The file's name without .yaml is the workflow's id. A conversation that works in a linked git worktree of the project reads the project's files, so a branch's change to a workflow applies once the project's checkout holds it; list shows the worktree's own beside them while they differ, and use --worktree picks one.

Fields:
  name          What the Workflow menu shows, so name it as a menu item: the way of working in a few words, never the task at hand, in English Title Case or as the user's language writes a menu item. With no colon, plus sign or brackets; check warns of a name that has. Good: Review Team, Parallel Development, 并行开发. Bad: Payments refactor: lead + 2 workers, Review (strict), 支付重构：主管 + 两个 worker. Required.
  instructions  For the agent leading the conversation: when to use which profile and how to split the work. Optional.
  subagent_instructions  For every subagent of the conversation, the user's profiles' included, added to its system prompt after Jush's own and before its profile's instructions: what all of them share, such as when to message the lead. Optional.
  user_profiles  false keeps the user's own profiles out, so the conversation spawns only the workflow's. Optional, true by default; a profile of the workflow's takes the place of a user's of the same id.
  pool          true turns on a project-wide worker pool: workers run as project conversations folded under a pinned Worker Pool row in the sidebar, shared by every conversation in the project alongside any board defined here. Only a user in the Workflow menu can enable or leave a pool workflow (never `jush agent workflows use`). Optional, false by default.
  board         Optional read-only task board, updated via `jush board` (per conversation, or shared across the project when `pool: true`), isolated per workflow: false (off, default), true (built-in 5-column board: agent, task, status, elapsed, updated), or an object with:
    enabled       true by default; false turns the board off while keeping its schema checked.
    title         Optional single-line window title (max 64 chars); defaults to Task Board.
    columns       Required list of columns when enabled. Each has:
      id            1 to 32 lowercase letters, digits, hyphens and underscores starting with a letter; unique. Required.
      label         Single-line header (1 to 64 chars). Required.
      type          One of: subagent, string, number, boolean, enum, datetime, duration, elapsed. Required.
      options       Required for enum: list of strings or { value, label?, tone? } where tone is neutral, accent, success, warning or danger.
      unit          Optional suffix (max 16 chars) for number, such as "%".
      display       Optional for datetime: absolute (default) or relative.
      auto          Optional auto-stamp: created or updated for datetime; created for elapsed.
  profiles      The workflow's profiles, a list. Required. Each has:
    id            The --profile value of jush agent spawn: 1 to 40 lowercase letters, digits and hyphens, starting with a letter; not default; unique in the list. Required.
    description   When an agent should use it: one line, which jush agent profiles list shows. Required.
    instructions  Added to the child's system prompt after Jush's own: what this kind of subagent is for and how it works. Optional.
    spawning      true lets its children spawn children of their own. Optional, false by default.
    web_search    false turns vendor-hosted web search off for its children while their provider has it on. Optional, true by default.
    model         A model id of an entry jush providers show shows. Optional: without it, the child runs on its parent's model.
    provider      The provider entry that serves the model, by its name as jush providers list shows it, or its id when several share the name. Optional: without it, the first of the user's entries that offers the model serves it; needs model.
    effort        An effort the model lists, or off for no thinking. Optional, the model's first effort by default; needs model.
    tier          A service tier the model offers, such as fast. Optional, the vendor's default tier by default; needs model.
    context       The context window its children use: full, a size up to the model's window such as 350K, 1M or 272000, or default for the user's context limit on the model. Optional, default by default; any but default needs model.

A workflow sets no limits: how many subagents run at once and how deep they go stay the user's Settings > Subagents. Check a file you wrote or changed with jush agent workflows check <file> before you report it.

Example, .jush/workflows/review.yaml:

name: Review Team
instructions: |
  Have reviewer check every change before you report it.
  Use explore for any search across more than one package.
profiles:
  - id: explore
    description: Use for finding code and call sites; it reports and changes nothing.
    model: claude-sonnet-5-5
    effort: low
    context: 300K
    instructions: |
      Read and report where things are. Never change a file.
  - id: reviewer
    description: Use to review a finished change before reporting it.
    instructions: |
      Review the diff for bugs and missed cases; change nothing."#;

/// A workflow file, as the format allows it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    /// What the Workflow menu shows.
    #[garde(length(chars, min = 1), custom(one_line))]
    pub name: String,
    /// The root's instructions while the workflow is chosen.
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)))]
    pub instructions: Option<String>,
    /// What every child of the conversation is told, before its profile's
    /// instructions.
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)))]
    pub subagent_instructions: Option<String>,
    /// Whether the conversation spawns the user's enabled profiles beside
    /// the workflow's.
    #[serde(default = "user_profiles_default")]
    #[garde(skip)]
    pub user_profiles: bool,
    /// Whether this workflow enables a project-wide worker pool shared across
    /// every conversation in the project.
    #[serde(default)]
    #[garde(skip)]
    pub pool: bool,
    /// Optional task board enabled by this workflow.
    #[serde(default)]
    #[garde(dive)]
    pub board: Option<WorkflowBoard>,
    #[garde(dive, custom(unique_ids))]
    pub profiles: Vec<WorkflowProfile>,
}

/// The `board` field of a workflow file: a boolean toggle or a full config.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Validate)]
#[serde(untagged)]
pub enum WorkflowBoard {
    Toggle(#[garde(skip)] bool),
    Config(#[garde(dive)] WorkflowBoardConfig),
}

/// Custom task board configuration in a workflow file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct WorkflowBoardConfig {
    #[serde(default = "board_enabled_default")]
    #[garde(skip)]
    pub enabled: bool,
    #[serde(default)]
    #[garde(inner(length(chars, min = 1, max = 64), custom(one_line)))]
    pub title: Option<String>,
    #[serde(default)]
    #[garde(dive, custom(board_columns_valid(self.enabled)))]
    pub columns: Vec<WorkflowBoardColumn>,
}

/// One column declared in a workflow's `board.columns`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct WorkflowBoardColumn {
    #[garde(custom(column_id))]
    pub id: String,
    #[garde(length(chars, min = 1, max = 64), custom(one_line))]
    pub label: String,
    #[serde(rename = "type")]
    #[garde(skip)]
    pub kind: BoardColumnType,
    #[serde(default)]
    #[garde(custom(column_options(self.kind)))]
    pub options: Option<Vec<WorkflowBoardOption>>,
    #[serde(default)]
    #[garde(inner(length(chars, min = 1, max = 16), custom(one_line)), custom(column_unit(self.kind)))]
    pub unit: Option<String>,
    #[serde(default)]
    #[garde(custom(column_display(self.kind)))]
    pub display: Option<BoardDatetimeDisplay>,
    #[serde(default)]
    #[garde(custom(column_auto(self.kind)))]
    pub auto: Option<BoardAutoStamp>,
}

/// One option of an `enum` column in YAML: a string shorthand or an object.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum WorkflowBoardOption {
    Shorthand(String),
    Full(WorkflowBoardOptionFull),
}

/// Full object form of an `enum` option in YAML.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowBoardOptionFull {
    pub value: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub tone: BoardTone,
}

impl WorkflowBoardOption {
    fn value(&self) -> &str {
        match self {
            Self::Shorthand(value) => value,
            Self::Full(full) => &full.value,
        }
    }

    fn into_protocol(&self) -> BoardEnumOption {
        match self {
            Self::Shorthand(value) => BoardEnumOption {
                value: value.clone(),
                label: value.clone(),
                tone: BoardTone::Neutral,
            },
            Self::Full(full) => BoardEnumOption {
                value: full.value.clone(),
                label: full.label.clone().unwrap_or_else(|| full.value.clone()),
                tone: full.tone,
            },
        }
    }
}

/// One profile of a workflow: the fields of a user's profile, its model by
/// its id alone.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct WorkflowProfile {
    /// The `--profile` value.
    #[garde(custom(profile_id))]
    pub id: String,
    #[garde(length(chars, min = 1), custom(one_line))]
    pub description: String,
    /// Added to the child's system prompt after the product's.
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)))]
    pub instructions: Option<String>,
    /// Whether its children may spawn children of their own.
    #[serde(default)]
    #[garde(skip)]
    pub spawning: bool,
    /// Whether its children may use vendor-hosted web search while their
    /// provider entry enables it.
    #[serde(default = "web_search_default")]
    #[garde(skip)]
    pub web_search: bool,
    /// A model id, looked for in the user's provider entries in their
    /// order; none for the parent's model.
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)))]
    pub model: Option<String>,
    /// The name or id of the user's provider entry that serves the model;
    /// none for the first entry that offers it.
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)), custom(needs_model(&self.model)))]
    pub provider: Option<String>,
    /// An effort the model lists, or `off`; none for the model's first.
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)), custom(needs_model(&self.model)))]
    pub effort: Option<String>,
    /// A tier the model offers; none for the vendor's default.
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)), custom(needs_model(&self.model)))]
    pub tier: Option<String>,
    /// The Context its children use; none, as `default`, for the user's
    /// limit on the model.
    #[serde(default)]
    #[garde(custom(context_needs_model(&self.model)))]
    pub context: Option<ContextChoice>,
}

impl Workflow {
    /// The resolved board schema when this workflow enables a task board; none
    /// when `board` is omitted or disabled.
    pub fn board_schema(&self) -> Option<BoardSchema> {
        match self.board.as_ref()? {
            WorkflowBoard::Toggle(false) => None,
            WorkflowBoard::Toggle(true) => Some(BoardSchema::default_parallel()),
            WorkflowBoard::Config(config) if !config.enabled => None,
            WorkflowBoard::Config(config) => Some(BoardSchema {
                title: config.title.clone(),
                built_in: false,
                columns: config
                    .columns
                    .iter()
                    .map(|column| BoardColumn {
                        id: column.id.clone(),
                        label: column.label.clone(),
                        kind: column.kind,
                        options: column
                            .options
                            .as_ref()
                            .map(|opts| opts.iter().map(WorkflowBoardOption::into_protocol).collect()),
                        unit: column.unit.clone(),
                        display: column.display,
                        auto: column.auto,
                    })
                    .collect(),
            }),
        }
    }

    /// Why the name does not read as a menu item, for `check` to warn of:
    /// holding a colon, a plus sign or a bracket. The workflow works whatever
    /// its name.
    pub fn name_warning(&self) -> Option<String> {
        let mut faults = Vec::new();
        if self.name.contains(MENU_NAME_MARKS) {
            faults.push("has a colon, a plus sign or brackets".to_owned());
        }
        if faults.is_empty() {
            return None;
        }
        Some(format!(
            "the name {} {}; the Workflow menu shows it as a menu item, the way of working in a few words, such as Review Team or Parallel Development.",
            self.name,
            faults.join(" and "),
        ))
    }
}

/// Why a workflow file does not read: the line and the field that are
/// wrong, with the lines around it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct WorkflowError(String);

impl WorkflowError {
    /// The first line alone, such as `line 3 column 9: … for
    /// \`profiles[0].id\``, for a list that shows one line per file.
    pub fn reason(&self) -> &str {
        let first = self.0.lines().next().unwrap_or_default();
        first.strip_prefix("error: ").unwrap_or(first)
    }
}

/// The workflow `text` describes, or what is wrong with it.
pub fn parse_workflow(text: &str) -> Result<Workflow, WorkflowError> {
    let options = serde_saphyr::options! {
        // `yes` is a string, as a description or an effort may be.
        strict_booleans: true,
    };
    serde_saphyr::from_str_with_options_valid(text, options)
        .map_err(|error| WorkflowError(error.to_string()))
}

/// A workflow offers the user's profiles unless its file says otherwise.
fn user_profiles_default() -> bool {
    true
}

/// A workflow profile allows vendor web search unless its file says otherwise.
fn web_search_default() -> bool {
    true
}

/// An object `board:` declaration enables the board unless `enabled: false`.
fn board_enabled_default() -> bool {
    true
}

/// The workflow id of a file named `name` in the workflows directory: its
/// name without `.yaml`; none for any other file.
pub fn workflow_id(name: &str) -> Option<&str> {
    name.strip_suffix(WORKFLOW_EXTENSION)
        .filter(|id| !id.is_empty() && !id.starts_with('.'))
}

fn one_line(value: &str, _: &()) -> garde::Result {
    if value.contains(['\n', '\r']) {
        return Err(garde::Error::new("is more than one line"));
    }
    Ok(())
}

/// The same rule as a user profile's name (`crates/backend-accounts/src/subagents.rs`),
/// whose limit of 40 characters that crate owns.
fn profile_id(value: &str, _: &()) -> garde::Result {
    let mut chars = value.chars();
    let well_formed = chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '-')
        && value.len() <= 40;
    if !well_formed {
        return Err(garde::Error::new(
            "is not 1 to 40 lowercase letters, digits and hyphens starting with a letter",
        ));
    }
    if value == "default" {
        return Err(garde::Error::new(
            "is default, which names the parent's own profile",
        ));
    }
    Ok(())
}

fn unique_ids(profiles: &[WorkflowProfile], _: &()) -> garde::Result {
    for (index, profile) in profiles.iter().enumerate() {
        if profiles[..index].iter().any(|earlier| earlier.id == profile.id) {
            return Err(garde::Error::new(format!(
                "has the id {} twice",
                profile.id
            )));
        }
    }
    Ok(())
}

fn needs_model<T>(model: &Option<String>) -> impl FnOnce(&Option<T>, &()) -> garde::Result + '_ {
    move |value, _| {
        if value.is_some() && model.is_none() {
            return Err(garde::Error::new("needs model"));
        }
        Ok(())
    }
}

/// A Context of its own needs a model of its own; `default`, the user's
/// limit, needs none.
fn context_needs_model(
    model: &Option<String>,
) -> impl FnOnce(&Option<ContextChoice>, &()) -> garde::Result + '_ {
    move |value, context| {
        let own = value.filter(|choice| *choice != ContextChoice::Default);
        needs_model(model)(&own, context)
    }
}

fn column_id(value: &str, _: &()) -> garde::Result {
    let mut chars = value.chars();
    let valid = chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
        && value.len() <= 32;
    if !valid {
        return Err(garde::Error::new(
            "is not 1 to 32 lowercase letters, digits, hyphens and underscores starting with a letter",
        ));
    }
    Ok(())
}

fn board_columns_valid(enabled: bool) -> impl FnOnce(&[WorkflowBoardColumn], &()) -> garde::Result {
    move |columns, _| {
        if enabled && columns.is_empty() {
            return Err(garde::Error::new(
                "needs at least one column (or use `board: true` for the built-in columns)",
            ));
        }
        for (index, column) in columns.iter().enumerate() {
            if columns[..index].iter().any(|earlier| earlier.id == column.id) {
                return Err(garde::Error::new(format!("has the column id {} twice", column.id)));
            }
        }
        Ok(())
    }
}

fn column_options(
    kind: BoardColumnType,
) -> impl FnOnce(&Option<Vec<WorkflowBoardOption>>, &()) -> garde::Result {
    move |options, _| {
        if kind != BoardColumnType::Enum {
            if options.is_some() {
                return Err(garde::Error::new("is only allowed on enum columns"));
            }
            return Ok(());
        }
        let Some(options) = options.as_deref() else {
            return Err(garde::Error::new("is required for enum columns"));
        };
        if options.is_empty() {
            return Err(garde::Error::new("must list at least one option"));
        }
        for (index, option) in options.iter().enumerate() {
            let value = option.value();
            if value.is_empty()
                || value.chars().count() > 64
                || value.trim() != value
                || value.contains(['\n', '\r'])
            {
                return Err(garde::Error::new(format!(
                    "option value {value:?} must be 1 to 64 single-line trimmed characters"
                )));
            }
            if let WorkflowBoardOption::Full(full) = option
                && let Some(label) = &full.label
                && (label.is_empty() || label.chars().count() > 64 || label.contains(['\n', '\r']))
            {
                return Err(garde::Error::new(format!(
                    "option label {label:?} must be 1 to 64 single-line characters"
                )));
            }
            if options[..index].iter().any(|earlier| earlier.value() == value) {
                return Err(garde::Error::new(format!("has the option value {value:?} twice")));
            }
        }
        Ok(())
    }
}

fn column_unit(kind: BoardColumnType) -> impl FnOnce(&Option<String>, &()) -> garde::Result {
    move |unit, _| {
        if unit.is_some() && kind != BoardColumnType::Number {
            return Err(garde::Error::new("is only allowed on number columns"));
        }
        Ok(())
    }
}

fn column_display(
    kind: BoardColumnType,
) -> impl FnOnce(&Option<BoardDatetimeDisplay>, &()) -> garde::Result {
    move |display, _| {
        if display.is_some() && kind != BoardColumnType::Datetime {
            return Err(garde::Error::new("is only allowed on datetime columns"));
        }
        Ok(())
    }
}

fn column_auto(
    kind: BoardColumnType,
) -> impl FnOnce(&Option<BoardAutoStamp>, &()) -> garde::Result {
    move |auto, _| {
        let Some(auto) = *auto else {
            return Ok(());
        };
        match (kind, auto) {
            (BoardColumnType::Datetime, BoardAutoStamp::Created | BoardAutoStamp::Updated) => Ok(()),
            (BoardColumnType::Elapsed, BoardAutoStamp::Created) => Ok(()),
            (BoardColumnType::Elapsed, BoardAutoStamp::Updated) => {
                Err(garde::Error::new("elapsed columns only allow auto: created"))
            }
            _ => Err(garde::Error::new(
                "is only allowed on datetime (created, updated) and elapsed (created) columns",
            )),
        }
    }
}
