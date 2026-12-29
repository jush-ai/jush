//! The conversation database's history: each schema a server may hold before the
//! current one, oldest first, and the step from it to the next.

use super::{Alternative, ReadBlob};

type Shipped = super::Shipped<dyn ReadBlob>;
/// The step of each schema of the history, as its own module says it.
type Migration = super::Migration<dyn ReadBlob>;

mod from_0_1_65_dev_contents_once;
mod from_0_1_5708;
mod from_0_1_5738;
mod from_0_1_5742;
mod from_0_1_5785;
mod from_0_1_65_dev_directories_follow_moves;
mod from_0_1_65_dev_source_host;
mod from_0_1_65_dev_video_sizes;
mod from_0_1_65_dev_commands_left_running;
mod from_0_1_65_dev_jush;
mod from_0_1_65_dev_comments_on;
mod from_0_1_65_dev_subagent_web_search;
mod from_0_2_6247;
mod from_0_2_6342;
mod from_0_2_6346;
mod from_0_2_6374;
mod from_0_2_6483;
mod from_0_3_6551;
mod from_0_3_6551_dev_plugins;

// The server already had web search and Skydive, but no command labels
// or assignment IDs. Keep its newer dispatch and withdrawal evidence.
// SDK 0.2.6247 shipped the same SQL as the server before `comments_on`.
// Enter after both of that server's steps, not a second copy of that SQL.
const BEFORE_LABELS: &str = include_str!("from_0_1_65_one_core_per_user.sql");
pub(super) const ALTERNATIVES: &[Alternative<dyn ReadBlob>] = &[
    Alternative::Also { sql: include_str!("from_0_3_6564.sql"), from: BEFORE_LABELS },
    Alternative::Also { sql: include_str!("from_0_3_6564_dev_jobs.sql"), from: BEFORE_LABELS },
    Alternative::Also { sql: include_str!("from_0_3_6564_dev_withdrawals.sql"), from: BEFORE_LABELS },
];

pub(super) const HISTORY: &[Shipped] = &[
    Shipped {
        sql: include_str!("from_0_1_65_dev_contents_once.sql"),
        migration: from_0_1_65_dev_contents_once::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5708.sql"),
        migration: from_0_1_5708::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5738.sql"),
        migration: from_0_1_5738::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5742.sql"),
        migration: from_0_1_5742::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5785.sql"),
        migration: from_0_1_5785::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_directories_follow_moves.sql"),
        migration: from_0_1_65_dev_directories_follow_moves::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_source_host.sql"),
        migration: from_0_1_65_dev_source_host::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_video_sizes.sql"),
        migration: from_0_1_65_dev_video_sizes::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_commands_left_running.sql"),
        migration: from_0_1_65_dev_commands_left_running::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_jush.sql"),
        migration: from_0_1_65_dev_jush::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_comments_on.sql"),
        migration: from_0_1_65_dev_comments_on::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_subagent_web_search.sql"),
        migration: from_0_1_65_dev_subagent_web_search::MIGRATION,
    },
    Shipped {
        sql: BEFORE_LABELS,
        migration: from_0_2_6247::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_2_6342.sql"),
        migration: from_0_2_6342::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_2_6346.sql"),
        migration: from_0_2_6346::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_2_6374.sql"),
        migration: from_0_2_6374::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_2_6483.sql"),
        migration: from_0_2_6483::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6551.sql"),
        migration: from_0_3_6551::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6551_dev_plugins.sql"),
        migration: from_0_3_6551_dev_plugins::MIGRATION,
    },
];
