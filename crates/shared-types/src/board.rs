//! A workflow-defined task board: its column schema, typed cell values, rows,
//! and the prompt text that teaches agents its columns.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{MAX_SAFE_INTEGER, Nullable, Timestamp};

/// Semantic tag tone for an `enum` column option, matching `Tag.vue`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardTone {
    #[default]
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
}

/// What kind of value a board column holds and how it displays it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardColumnType {
    Subagent,
    String,
    Number,
    Boolean,
    Enum,
    Datetime,
    Duration,
    Elapsed,
}

impl BoardColumnType {
    /// The lowercase schema word for this column type.
    pub fn word(self) -> &'static str {
        match self {
            Self::Subagent => "subagent",
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Enum => "enum",
            Self::Datetime => "datetime",
            Self::Duration => "duration",
            Self::Elapsed => "elapsed",
        }
    }
}

/// How a `datetime` column renders its timestamp.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardDatetimeDisplay {
    #[default]
    Absolute,
    Relative,
}

/// Automatic server timestamp behavior on row creation or update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardAutoStamp {
    Created,
    Updated,
}

/// One declared option of an `enum` column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardEnumOption {
    #[garde(length(chars, min = 1, max = 64))]
    pub value: String,
    #[garde(length(chars, min = 1, max = 64))]
    pub label: String,
    #[serde(default)]
    #[garde(skip)]
    pub tone: BoardTone,
}

/// One column of a board schema, in display order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardColumn {
    #[garde(length(chars, min = 1, max = 32))]
    pub id: String,
    #[garde(length(chars, min = 1, max = 64))]
    pub label: String,
    #[serde(rename = "type")]
    #[garde(skip)]
    pub kind: BoardColumnType,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "Vec<BoardEnumOption>")]
    #[garde(dive)]
    pub options: Option<Vec<BoardEnumOption>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(inner(length(chars, min = 1, max = 16)))]
    pub unit: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "BoardDatetimeDisplay")]
    #[garde(skip)]
    pub display: Option<BoardDatetimeDisplay>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "BoardAutoStamp")]
    #[garde(skip)]
    pub auto: Option<BoardAutoStamp>,
}

/// The resolved schema of an enabled board: its optional title and columns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardSchema {
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(inner(length(chars, min = 1, max = 64)))]
    pub title: Option<String>,
    /// True when expanded from the built-in `board: true` preset rather than
    /// custom workflow columns, so the UI localizes its default labels.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[garde(skip)]
    pub built_in: bool,
    #[garde(length(min = 1), dive)]
    pub columns: Vec<BoardColumn>,
}

impl BoardSchema {
    /// The built-in 5-column parallel task board used when a workflow writes
    /// `board: true`.
    pub fn default_parallel() -> Self {
        Self {
            title: None,
            built_in: true,
            columns: vec![
                BoardColumn {
                    id: "agent".to_owned(),
                    label: "Agent".to_owned(),
                    kind: BoardColumnType::Subagent,
                    options: None,
                    unit: None,
                    display: None,
                    auto: None,
                },
                BoardColumn {
                    id: "task".to_owned(),
                    label: "Task".to_owned(),
                    kind: BoardColumnType::String,
                    options: None,
                    unit: None,
                    display: None,
                    auto: None,
                },
                BoardColumn {
                    id: "status".to_owned(),
                    label: "Status".to_owned(),
                    kind: BoardColumnType::Enum,
                    options: Some(vec![
                        BoardEnumOption {
                            value: "queued".to_owned(),
                            label: "Queued".to_owned(),
                            tone: BoardTone::Neutral,
                        },
                        BoardEnumOption {
                            value: "running".to_owned(),
                            label: "Running".to_owned(),
                            tone: BoardTone::Accent,
                        },
                        BoardEnumOption {
                            value: "blocked".to_owned(),
                            label: "Blocked".to_owned(),
                            tone: BoardTone::Warning,
                        },
                        BoardEnumOption {
                            value: "done".to_owned(),
                            label: "Done".to_owned(),
                            tone: BoardTone::Success,
                        },
                        BoardEnumOption {
                            value: "failed".to_owned(),
                            label: "Failed".to_owned(),
                            tone: BoardTone::Danger,
                        },
                    ]),
                    unit: None,
                    display: None,
                    auto: None,
                },
                BoardColumn {
                    id: "elapsed".to_owned(),
                    label: "Elapsed".to_owned(),
                    kind: BoardColumnType::Elapsed,
                    options: None,
                    unit: None,
                    display: None,
                    auto: None,
                },
                BoardColumn {
                    id: "updated".to_owned(),
                    label: "Updated".to_owned(),
                    kind: BoardColumnType::Datetime,
                    options: None,
                    unit: None,
                    display: None,
                    auto: Some(BoardAutoStamp::Updated),
                },
            ],
        }
    }

    /// Finds a column by id.
    pub fn column(&self, id: &str) -> Option<&BoardColumn> {
        self.columns.iter().find(|column| column.id == id)
    }

    /// Compact schema description injected into the lead agent's workflow
    /// context and every subagent's shared workflow instructions.
    pub fn instructions_text(&self) -> String {
        let mut out = String::from("Task board (`jush board set <row> <col=value>...`, `remove`, `clear`, `list`; `self` names your agent number; `col=` clears; embed live in a reply with `<board />` on its own line):");
        for column in &self.columns {
            let _ = write!(out, "\n- {} ({}): {}", column.id, column.kind.word(), column.label);
            match column.kind {
                BoardColumnType::Subagent => {
                    out.push_str(" — agent number or `self`");
                }
                BoardColumnType::Enum => {
                    if let Some(options) = &column.options {
                        let values: Vec<&str> = options.iter().map(|opt| opt.value.as_str()).collect();
                        let _ = write!(out, " — {}", values.join(" | "));
                    }
                }
                BoardColumnType::Datetime => {
                    out.push_str(" — `now` or ISO-8601");
                    if let Some(auto) = column.auto {
                        let word = match auto {
                            BoardAutoStamp::Created => "auto on create",
                            BoardAutoStamp::Updated => "auto on every set",
                        };
                        let _ = write!(out, " ({word})");
                    }
                }
                BoardColumnType::Duration => {
                    out.push_str(" — span such as `45s`, `2m14s`, `1h5m`");
                }
                BoardColumnType::Elapsed => {
                    out.push_str(" — `now` to start, `stop` to freeze, or ISO-8601");
                    if matches!(column.auto, Some(BoardAutoStamp::Created)) {
                        out.push_str(" (auto-started on create)");
                    }
                }
                BoardColumnType::Number => {
                    if let Some(unit) = &column.unit {
                        let _ = write!(out, " ({unit})");
                    }
                }
                BoardColumnType::Boolean => {
                    out.push_str(" — `true` or `false`");
                }
                BoardColumnType::String => {}
            }
        }
        out
    }
}

/// A typed value stored in one cell of a board row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum BoardCellValue {
    Subagent {
        #[garde(range(max = MAX_SAFE_INTEGER))]
        number: u64,
        /// Absent on older cells and on the board's main agent.
        #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
        #[schemars(with = "crate::ConversationId")]
        #[garde(skip)]
        conversation_id: Option<crate::ConversationId>,
    },
    String {
        #[garde(skip)]
        value: String,
    },
    Number {
        #[garde(custom(finite_number))]
        value: f64,
    },
    Boolean {
        #[garde(skip)]
        value: bool,
    },
    Enum {
        #[garde(length(chars, min = 1, max = 64))]
        value: String,
    },
    Datetime {
        #[garde(skip)]
        at: Timestamp,
    },
    Duration {
        #[garde(range(max = MAX_SAFE_INTEGER))]
        ms: u64,
    },
    Elapsed {
        #[garde(skip)]
        since: Timestamp,
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<Timestamp>")]
        #[garde(skip)]
        until: Option<Timestamp>,
    },
}

fn finite_number(value: &f64, _: &()) -> garde::Result {
    if !value.is_finite() {
        return Err(garde::Error::new("must be a finite number"));
    }
    Ok(())
}

/// One row on a conversation's task board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardRow {
    #[garde(length(chars, min = 1, max = 64))]
    pub key: String,
    #[garde(dive)]
    pub cells: BTreeMap<String, BoardCellValue>,
    #[garde(skip)]
    pub updated_at: Timestamp,
}

/// Which way a sorted column runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardSortDirection {
    Asc,
    Desc,
}

/// How the user sorted a board: by one column, which the board may have lost
/// since.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardSort {
    #[garde(length(chars, min = 1, max = 32))]
    pub column_id: String,
    #[garde(skip)]
    pub direction: BoardSortDirection,
}

/// A conversation's task board as carried on `ConversationMetadata`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct ConversationBoard {
    /// Whether the active workflow currently enables the board; false when
    /// historical rows remain after switching away from a board workflow.
    #[garde(skip)]
    pub enabled: bool,
    /// True when expanded from `board: true`, so the UI localizes its default
    /// column headers and status labels into the page's language.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[garde(skip)]
    pub built_in: bool,
    /// Optional custom title from the workflow; null uses the UI default.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(inner(length(chars, min = 1, max = 64)))]
    pub title: Option<String>,
    #[garde(dive)]
    pub columns: Vec<BoardColumn>,
    /// In the order they were added, whatever `sort` says.
    #[garde(dive)]
    pub rows: Vec<BoardRow>,
    /// How the user sorted the board; absent for the order of `rows`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "BoardSort")]
    #[garde(dive)]
    pub sort: Option<BoardSort>,
}
