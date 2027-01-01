//! The control database's history: each schema a server may hold before the
//! current one, oldest first, and the step from it to the next.
//!
//! The schemas of the subagent limits, without Detect Title, of the kept
//! limits and of the plugins' secrets and their read states no server keeps,
//! but development databases do, and a server's migrate through them.

use super::{Branch, Shipped};

mod ledger;
mod shared;
mod from_0_1_11;
mod from_0_1_13;
mod from_0_1_15;
mod from_0_1_16;
mod from_0_1_17;
mod from_0_1_18;
mod from_0_1_20;
mod from_0_1_21;
mod from_0_1_22_dev_20261011t123543z;
mod from_0_1_22_dev_subagent_limits;
mod from_0_1_22_dev_no_detect_title;
mod from_0_1_22_dev_kept_limits;
mod from_0_1_22_dev_plugin_secrets_unread;
mod from_0_1_22_dev_plugin_secrets;
mod from_0_1_22_dev_credentials;
mod from_0_1_22_dev_passkeys;
mod from_0_1_22_dev_signed_in_browsers;
mod from_0_1_22_dev_saved_messages;
mod from_0_1_22_dev_administered_accounts;
mod from_0_1_22_dev_workflows;
mod from_0_1_22_dev_saved_edits;
mod from_0_1_22_dev_device_names;
mod from_0_1_22_dev_profile_contexts;
mod from_0_1_22_dev_config_format_2;
mod from_0_1_22_dev_account_rotation;
mod from_0_1_22_dev_placeholder_titles;
mod from_0_1_22_dev_interrupted_turns;
mod from_0_1_22_dev_reachable_hosts;
mod from_0_1_22_dev_shares;
mod from_0_1_22_dev_20261015t105826z;
mod from_0_1_22_dev_20261015t134426z;
mod from_0_1_22_dev_20261016t043704z;
mod from_0_1_22_dev_20261016t095626z;
mod from_0_1_22;
mod from_0_1_25;
mod from_0_1_27;
mod from_0_1_32;
mod from_0_1_36;
mod from_0_1_37;
mod from_0_1_44;
mod from_0_1_48;
mod from_0_1_63;
mod from_0_1_65;
mod from_0_1_5409;
mod from_0_1_5469;
mod from_0_1_5541;
mod from_0_1_5565;
mod from_0_1_5586;
mod from_0_1_5614;
mod from_0_1_5658;
mod from_0_1_5672;
mod from_0_1_5738;
mod from_0_1_5742;
mod from_0_1_5751;
mod from_0_1_5773;
mod from_0_1_5785;
mod from_0_1_5842;
mod from_0_1_5844;
mod from_0_1_5860;
mod from_0_1_5876;
mod from_0_1_5896;
mod from_0_1_5912;
mod from_0_1_5922;
mod from_0_1_5928;
mod from_0_1_5943;
mod from_0_1_5950;
mod from_0_1_5960;
mod from_0_1_5979;
mod from_0_1_5979_reply_block_shares;
mod from_0_1_65_dev_device_storage;
mod from_0_1_65_dev_skill_size_failures;
mod from_0_1_65_dev_live_tabs;
mod from_0_1_65_dev_pins;
mod from_0_1_65_dev_jush;
mod from_0_1_65_dev_wakes;
mod from_0_1_65_dev_elevation;
mod from_0_1_65_dev_subscriptions_machine;
mod from_0_1_65_dev_device_tabs;
mod from_0_1_65_dev_interrupted_roots;
mod from_0_1_65_dev_comments_on;
mod from_0_1_65_dev_subagent_web_search;
mod from_0_1_65_dev_account_machines;
mod from_0_1_65_dev_device_skills;
mod from_0_1_65_dev_schedule_agents;
mod from_0_1_65_dev_wake_agents;
mod from_0_1_65_dev_task_board;
mod from_0_1_65_dev_credential_requests;
mod from_0_1_5979_devices;
mod from_0_1_5979_subscription_devices;
mod from_0_1_5979_archived_at;
mod from_0_1_5979_cloud_isolation;
mod from_0_1_5979_device_requests;
mod from_0_1_5979_asked_ends;
mod from_0_1_5979_format_3;
mod from_0_1_5979_media_jobs;
mod from_0_1_5979_network_policy;
mod from_0_1_5979_port_forward_routes;
mod from_0_1_5979_suggested_reply_history;
mod from_0_1_5979_suggested_reply_words;
mod from_0_1_5979_conversation_work;
mod from_0_3_6493;
mod from_0_3_6495;
mod from_0_3_6498;
mod from_0_3_6503;
mod from_0_3_6503_dev_subagent_conversations;
mod from_0_3_6520;
mod from_0_3_6556;
mod from_0_3_6580;
mod from_0_3_6581;
mod from_0_3_6590;
mod from_0_3_6559_dev_delegation;
mod from_0_3_6559_dev_saved_turn;
mod from_0_3_6564_dev_jobs;
mod from_0_3_6564_dev_finishes;
mod from_0_3_6564_dev_lookups;
mod from_0_3_6626;
mod from_0_3_6629;
mod from_0_3_6646;
mod from_0_3_6648;
mod from_0_3_6661;
mod from_0_3_6662;

/// Before rounds kept their own caller, only a chain of first assignments
/// back to a top-level conversation had an unambiguous return address. The
/// old server can also still deliver its outstanding notices by their keys.
pub(super) fn check_delegations(db: &rusqlite::Connection) -> Result<(), super::StorageError> {
    let legacy: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('subagent_conversations')
                        WHERE name = 'spawner_conversation_id')", [], |row| row.get(0),
    )?;
    if !legacy { return Ok(()) }
    let busy: bool = db.query_row(
        "WITH RECURSIVE proven(id) AS (
           SELECT s.conversation_id FROM subagent_conversations s
             JOIN conversations c ON c.id = s.spawner_conversation_id
            WHERE s.round = 1 AND NOT EXISTS (
              SELECT 1 FROM subagent_conversations WHERE conversation_id = c.id)
           UNION ALL
           SELECT s.conversation_id FROM subagent_conversations s
             JOIN proven ON proven.id = s.spawner_conversation_id WHERE s.round = 1
         )
         SELECT EXISTS(SELECT 1 FROM pending_wakes WHERE wake_kind = 'subagent')
             OR EXISTS(SELECT 1 FROM subagent_conversations s WHERE s.ended_at IS NULL
                       AND NOT EXISTS (SELECT 1 FROM proven WHERE id = s.conversation_id))",
        [], |row| row.get(0),
    )?;
    if busy { return Err(super::StorageError::LegacyDelegations) }
    Ok(())
}

pub(super) const HISTORY: &[Shipped] = &[
    Shipped {
        sql: include_str!("from_0_1_11.sql"),
        migration: from_0_1_11::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_13.sql"),
        migration: from_0_1_13::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_15.sql"),
        migration: from_0_1_15::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_16.sql"),
        migration: from_0_1_16::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_17.sql"),
        migration: from_0_1_17::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_18.sql"),
        migration: from_0_1_18::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_20.sql"),
        migration: from_0_1_20::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_21.sql"),
        migration: from_0_1_21::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_20261011t123543z.sql"),
        migration: from_0_1_22_dev_20261011t123543z::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_subagent_limits.sql"),
        migration: from_0_1_22_dev_subagent_limits::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_no_detect_title.sql"),
        migration: from_0_1_22_dev_no_detect_title::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_kept_limits.sql"),
        migration: from_0_1_22_dev_kept_limits::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_plugin_secrets_unread.sql"),
        migration: from_0_1_22_dev_plugin_secrets_unread::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_plugin_secrets.sql"),
        migration: from_0_1_22_dev_plugin_secrets::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_credentials.sql"),
        migration: from_0_1_22_dev_credentials::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_passkeys.sql"),
        migration: from_0_1_22_dev_passkeys::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_signed_in_browsers.sql"),
        migration: from_0_1_22_dev_signed_in_browsers::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_saved_messages.sql"),
        migration: from_0_1_22_dev_saved_messages::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_administered_accounts.sql"),
        migration: from_0_1_22_dev_administered_accounts::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_workflows.sql"),
        migration: from_0_1_22_dev_workflows::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_saved_edits.sql"),
        migration: from_0_1_22_dev_saved_edits::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_device_names.sql"),
        migration: from_0_1_22_dev_device_names::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_profile_contexts.sql"),
        migration: from_0_1_22_dev_profile_contexts::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_config_format_2.sql"),
        migration: from_0_1_22_dev_config_format_2::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_account_rotation.sql"),
        migration: from_0_1_22_dev_account_rotation::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_placeholder_titles.sql"),
        migration: from_0_1_22_dev_placeholder_titles::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_interrupted_turns.sql"),
        migration: from_0_1_22_dev_interrupted_turns::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_reachable_hosts.sql"),
        migration: from_0_1_22_dev_reachable_hosts::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_shares.sql"),
        migration: from_0_1_22_dev_shares::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_20261015t105826z.sql"),
        migration: from_0_1_22_dev_20261015t105826z::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_20261015t134426z.sql"),
        migration: from_0_1_22_dev_20261015t134426z::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_20261016t043704z.sql"),
        migration: from_0_1_22_dev_20261016t043704z::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22_dev_20261016t095626z.sql"),
        migration: from_0_1_22_dev_20261016t095626z::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_22.sql"),
        migration: from_0_1_22::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_25.sql"),
        migration: from_0_1_25::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_27.sql"),
        migration: from_0_1_27::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_32.sql"),
        migration: from_0_1_32::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_36.sql"),
        migration: from_0_1_36::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_37.sql"),
        migration: from_0_1_37::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_44.sql"),
        migration: from_0_1_44::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_48.sql"),
        migration: from_0_1_48::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_63.sql"),
        migration: from_0_1_63::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65.sql"),
        migration: from_0_1_65::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5409.sql"),
        migration: from_0_1_5409::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5469.sql"),
        migration: from_0_1_5469::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5541.sql"),
        migration: from_0_1_5541::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5565.sql"),
        migration: from_0_1_5565::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5586.sql"),
        migration: from_0_1_5586::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5614.sql"),
        migration: from_0_1_5614::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5658.sql"),
        migration: from_0_1_5658::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5672.sql"),
        migration: from_0_1_5672::MIGRATION,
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
        sql: include_str!("from_0_1_5751.sql"),
        migration: from_0_1_5751::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5773.sql"),
        migration: from_0_1_5773::MIGRATION,
    },    Shipped {
        sql: include_str!("from_0_1_5785.sql"),
        migration: from_0_1_5785::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5842.sql"),
        migration: from_0_1_5842::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5844.sql"),
        migration: from_0_1_5844::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5860.sql"),
        migration: from_0_1_5860::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5876.sql"),
        migration: from_0_1_5876::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5896.sql"),
        migration: from_0_1_5896::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5912.sql"),
        migration: from_0_1_5912::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5922.sql"),
        migration: from_0_1_5922::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5928.sql"),
        migration: from_0_1_5928::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5943.sql"),
        migration: from_0_1_5943::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5950.sql"),
        migration: from_0_1_5950::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5960.sql"),
        migration: from_0_1_5960::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979.sql"),
        migration: from_0_1_5979::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_reply_block_shares.sql"),
        migration: from_0_1_5979_reply_block_shares::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_format_3.sql"),
        migration: from_0_1_5979_format_3::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_media_jobs.sql"),
        migration: from_0_1_5979_media_jobs::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_subscription_devices.sql"),
        migration: from_0_1_5979_subscription_devices::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_cloud_isolation.sql"),
        migration: from_0_1_5979_cloud_isolation::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_network_policy.sql"),
        migration: from_0_1_5979_network_policy::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_port_forward_routes.sql"),
        migration: from_0_1_5979_port_forward_routes::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_archived_at.sql"),
        migration: from_0_1_5979_archived_at::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_suggested_reply_history.sql"),
        migration: from_0_1_5979_suggested_reply_history::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_suggested_reply_words.sql"),
        migration: from_0_1_5979_suggested_reply_words::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_device_requests.sql"),
        migration: from_0_1_5979_device_requests::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_devices.sql"),
        migration: from_0_1_5979_devices::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_asked_ends.sql"),
        migration: from_0_1_5979_asked_ends::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_5979_conversation_work.sql"),
        migration: from_0_1_5979_conversation_work::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_device_storage.sql"),
        migration: from_0_1_65_dev_device_storage::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_skill_size_failures.sql"),
        migration: from_0_1_65_dev_skill_size_failures::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_live_tabs.sql"),
        migration: from_0_1_65_dev_live_tabs::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_pins.sql"),
        migration: from_0_1_65_dev_pins::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_jush.sql"),
        migration: from_0_1_65_dev_jush::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_wakes.sql"),
        migration: from_0_1_65_dev_wakes::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_elevation.sql"),
        migration: from_0_1_65_dev_elevation::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_subscriptions_machine.sql"),
        migration: from_0_1_65_dev_subscriptions_machine::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_device_tabs.sql"),
        migration: from_0_1_65_dev_device_tabs::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_interrupted_roots.sql"),
        migration: from_0_1_65_dev_interrupted_roots::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_credential_requests.sql"),
        migration: from_0_1_65_dev_credential_requests::MIGRATION,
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
        sql: include_str!("from_0_1_65_dev_account_machines.sql"),
        migration: from_0_1_65_dev_account_machines::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_device_skills.sql"),
        migration: from_0_1_65_dev_device_skills::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_schedule_agents.sql"),
        migration: from_0_1_65_dev_schedule_agents::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_wake_agents.sql"),
        migration: from_0_1_65_dev_wake_agents::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_1_65_dev_task_board.sql"),
        migration: from_0_1_65_dev_task_board::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6493.sql"),
        migration: from_0_3_6493::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6495.sql"),
        migration: from_0_3_6495::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6498.sql"),
        migration: from_0_3_6498::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6503.sql"),
        migration: from_0_3_6503::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6503_dev_subagent_conversations.sql"),
        migration: from_0_3_6503_dev_subagent_conversations::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6520.sql"),
        migration: from_0_3_6520::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6556.sql"),
        migration: from_0_3_6556::MIGRATION,
    },
    SORT_BOARDS,
    WAIT_FOR_FAILURE,
    Shipped {
        sql: include_str!("from_0_3_6590.sql"),
        migration: from_0_3_6590::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6559_dev_delegation.sql"),
        migration: from_0_3_6559_dev_delegation::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6559_dev_saved_turn.sql"),
        migration: from_0_3_6559_dev_saved_turn::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6564_dev_jobs.sql"),
        migration: from_0_3_6564_dev_jobs::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6564_dev_finishes.sql"),
        migration: from_0_3_6564_dev_finishes::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6564_dev_lookups.sql"),
        migration: from_0_3_6564_dev_lookups::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6626.sql"),
        migration: from_0_3_6626::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6629.sql"),
        migration: from_0_3_6629::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6646.sql"),
        migration: from_0_3_6646::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6648.sql"),
        migration: from_0_3_6648::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6661.sql"),
        migration: from_0_3_6661::MIGRATION,
    },
    Shipped {
        sql: include_str!("from_0_3_6662.sql"),
        migration: from_0_3_6662::MIGRATION,
    },
];

const SORT_BOARDS: Shipped = Shipped {
    sql: include_str!("from_0_3_6580.sql"),
    migration: from_0_3_6580::MIGRATION,
};
const WAIT_FOR_FAILURE: Shipped = Shipped {
    sql: include_str!("from_0_3_6581.sql"),
    migration: from_0_3_6581::MIGRATION,
};

// The delegation snapshots were built without board sorts or failure waits.
// Only databases opened *at* those snapshots need the two extra steps. A
// database migrating through them from main has already taken both.
pub(super) const BRANCHES: &[Branch] = &[Branch {
    missing: &[SORT_BOARDS, WAIT_FOR_FAILURE],
    after: include_str!("from_0_3_6590.sql"),
    snapshots: &[
        include_str!("from_0_3_6559_dev_delegation.sql"),
        include_str!("from_0_3_6559_dev_saved_turn.sql"),
        include_str!("from_0_3_6564_dev_jobs.sql"),
        include_str!("from_0_3_6564_dev_finishes.sql"),
        include_str!("from_0_3_6564_dev_lookups.sql"),
        include_str!("from_0_3_6564_dev_assignments.sql"),
    ],
}];
