//! The conversation database's history: each schema a server may hold before the
//! current one, oldest first, and the step from it to the next.

use super::ReadBlob;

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
mod from_0_1_65_one_core_per_user;
mod from_0_2_6247;
mod from_0_2_6342;
mod from_0_2_6346;
mod from_0_2_6374;
mod from_0_2_6483;
mod from_0_3_6551;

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
        sql: include_str!("from_0_1_65_one_core_per_user.sql"),
        migration: from_0_1_65_one_core_per_user::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_2_6247.sql"),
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
];
