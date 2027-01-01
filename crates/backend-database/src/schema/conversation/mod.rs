//! The conversation database's history: each schema a server may hold before the
//! current one, oldest first, and the step from it to the next.

use super::Shipped;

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
mod from_0_1_65_dev_skydive;
mod from_0_3_6564;
mod from_0_3_6564_dev_jobs;
mod from_0_3_6628;
mod from_0_3_6641;
mod from_0_3_6661;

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
    },    Shipped {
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
        sql: include_str!("from_0_1_65_dev_skydive.sql"),
        migration: from_0_1_65_dev_skydive::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6564.sql"),
        migration: from_0_3_6564::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6564_dev_jobs.sql"),
        migration: from_0_3_6564_dev_jobs::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6628.sql"),
        migration: from_0_3_6628::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6641.sql"),
        migration: from_0_3_6641::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6661.sql"),
        migration: from_0_3_6661::MIGRATION,
    },
];
