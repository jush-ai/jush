//! The databases' migrations: the crate's test binary. Every step of each
//! database's history, taken from an empty database of its schema, must
//! leave the database a new one of the current schema would be, so that a
//! server that upgraded and one installed afresh hold the same tables.

use std::path::{Path, PathBuf};

use jush_backend_product_store::schema::PRODUCT;
use jush_backend_database::DatabaseKind;
use jush_backend_database::schema::ControlSteps;
use jush_backend_database::testing::{current, history, migrate, migrate_control, migrate_control_to, version_of};
use jush_web_api_protocol::ids::ProviderId;
use rusqlite::Connection;

/// The last control schema that held every user's records, which the tests
/// of the steps before it read.
const SHARED: &str = include_str!("../../src/schema/control/from_0_1_65_one_core_per_user.sql");

/// The schema of the core's database the split of `SHARED` writes.
const CORE_AT_SPLIT: &str = include_str!("../../src/schema/control/core_at_one_core_per_user.sql");

/// The schema of the server's product store the split of `SHARED` writes.
const PRODUCT_AT_SPLIT: &str = include_str!("../../src/schema/control/product_at_one_core_per_user.sql");

#[test]
fn every_step_of_the_control_history_leads_to_the_current_schema() {
    every_step_leads_to_the_current_schema(DatabaseKind::Control);
}

#[test]
fn every_step_of_the_conversation_history_leads_to_the_current_schema() {
    every_step_leads_to_the_current_schema(DatabaseKind::Conversation);
}

#[test]
fn every_step_of_the_core_history_leads_to_the_current_schema() {
    every_step_leads_to_the_current_schema(DatabaseKind::Core);
}

#[test]
fn the_histories_hold_the_schemas_the_split_writes() {
    for (name, split, current, history) in [
        ("core", CORE_AT_SPLIT, current(DatabaseKind::Core), history(DatabaseKind::Core)),
        ("product", PRODUCT_AT_SPLIT, PRODUCT.sql, PRODUCT.history_sql().collect()),
    ] {
        let written = version_of(split);
        let known = version_of(current) == written || history.into_iter().any(|sql| version_of(sql) == written);
        assert!(known, "a {name} the split wrote, of version {written}, has no step to the current {name} schema");
    }
}

#[test]
fn the_split_gives_each_user_a_core_and_a_product_store_and_moves_their_files_there() {
    /// The data directory, and no vault: the split seals nothing again.
    struct Directory(PathBuf);

    impl ControlSteps for Directory {
        fn data_directory(&self) -> &Path {
            &self.0
        }

        fn provider_config(&self, id: &ProviderId, _: &str, _: &[u8]) -> Result<Vec<u8>, String> {
            Err(format!("entry {id} is read by no step here"))
        }

        fn schedule_secret(&self, id: &str, _: &[u8]) -> Result<Vec<u8>, String> {
            Err(format!("schedule {id} is read by no step here"))
        }

        fn provider_endpoint_on_device(
            &self,
            id: &ProviderId,
            _: &[u8],
            _: &dyn Fn(&str) -> bool,
        ) -> Result<Option<(String, Vec<u8>)>, String> {
            Err(format!("entry {id} is read by no step here"))
        }

        fn provider_config_format_3(&self, id: &ProviderId, _: &[u8]) -> Result<Option<Vec<u8>>, String> {
            Err(format!("entry {id} is read by no step here"))
        }

        fn credential_values(&self, _: &str, _: &str, id: &str, _: &[u8]) -> Result<Vec<u8>, String> {
            Err(format!("credential {id} is read by no step here"))
        }

        fn schedule_plugin_secret(&self, _: &str, id: &str, _: &str, _: &[u8]) -> Result<Vec<u8>, String> {
            Err(format!("schedule {id} is read by no step here"))
        }

        fn put_blob(&self, _: &str, _: Vec<u8>) -> Result<String, String> {
            Err("no step here keeps a blob".to_owned())
        }
    }

    let data = tempfile::tempdir().unwrap();
    let databases = tempfile::tempdir().unwrap();
    let before = databases.path().join("before.sqlite");
    let connection = Connection::open(&before).unwrap();
    connection.execute_batch(SHARED).unwrap();
    connection.pragma_update(None, "user_version", version_of(SHARED)).unwrap();
    connection
        .execute_batch(
            "INSERT INTO users (id, email, nickname, password_hash, role, created_at) VALUES
               ('alex', 'alex@example.com', 'Alex', 'x', 'master', 1),
               ('sam', 'sam@example.com', 'Sam', 'x', 'user', 1),
               ('kim', 'kim@example.com', 'Kim', 'x', 'user', 1);
             INSERT INTO user_preferences (user_id, preferences) VALUES
               ('alex', '{\"appearance\":{\"theme\":\"dark\"},\"shortcuts\":{\"mac\":{},\"pc\":{}},
                 \"locale\":{\"timeZone\":\"Asia/Tokyo\",\"languages\":[\"ja-JP\"],\"language\":\"ja\"},\"resumeAtRetry\":true,
                 \"storage\":{\"temporary\":{\"unusedDays\":7,\"maxBytes\":null},\"cache\":{\"unusedDays\":30,\"maxBytes\":null}}}');
             INSERT INTO workspaces (id, user_id, name, icon, color, sort_order, created_at) VALUES
               ('home-a', 'alex', NULL, 'house', 'blue', 0, 1),
               ('home-s', 'sam', NULL, 'house', 'blue', 0, 1);
             INSERT INTO devices (id, user_id, kind, name, platform, token_hash, claimed_at) VALUES
               ('laptop', 'alex', 'user', 'Alex''s MacBook', 'macos', 'hash-a', 1),
               ('desktop', 'sam', 'user', 'Sam''s PC', 'windows', 'hash-s', 1);
             INSERT INTO devices (id, user_id, kind, machine, name, platform, token_hash, claimed_at, cloud_started_at,
               os, runner_version, runner_instance) VALUES
               ('cloud', 'alex', 'managed', 'cloud', 'Cloud', 'linux', 'hash-c', 1, 5,
                '{\"name\":\"Debian 13\",\"arch\":\"x86_64\"}', '0.1.65', -1);
             INSERT INTO proxies (id, name, config, created_at, updated_at) VALUES ('tokyo', 'Tokyo', x'00', 1, 1);
             INSERT INTO devices (id, user_id, kind, machine, name, platform, token_hash, claimed_at, cloud_started_at,
               proxy_id, storage) VALUES
               ('shared', 'alex', 'managed', 'subscriptions', 'Subscriptions', 'linux', 'hash-m', 1, 6, NULL, '{}'),
               ('own', 'sam', 'managed', 'account', 'Account', 'linux', NULL, 1, NULL, 'tokyo', NULL);
             UPDATE devices SET mark_number = 2, os = '{\"name\":\"macOS 27\",\"arch\":\"aarch64\"}', platform = 'darwin',
               storage = '{\"conversations\":[]}'
              WHERE id = 'laptop';
             INSERT INTO projects (id, user_id, device_id, path, sort_order, created_at, workspace_id) VALUES
               ('site', 'alex', 'laptop', '/Users/alex/site', 0, 1, 'home-a');
             INSERT INTO conversations (id, user_id, title, title_origin, pinned, sort_order, read_revision,
               target_kind, context_version, created_at, updated_at, workspace_id) VALUES
               ('draft', 'alex', 'Draft the release notes', 'user', 0, 1, 0, 'cloud', 1, 1, 1, 'home-a'),
               ('Plan', 'alex', 'Plan the launch', 'user', 0, 2, 0, 'cloud', 1, 1, 1, 'home-a'),
               ('budget', 'sam', 'Check the budget', 'user', 0, 1, 0, 'cloud', 1, 1, 1, 'home-s');
             INSERT INTO conversations (id, user_id, title, title_origin, archived_at, pinned, sort_order, read_revision,
               target_kind, target_device_id, target_path, target_project_id, target_worktree_name, target_worktree_path,
               context_version, created_at, updated_at, workspace_id) VALUES
               ('menu', 'alex', 'Fix the menu', 'user', 3, 0, 3, 0,
                'project', 'laptop', '/Users/alex/site', 'site', 'site-2', '/Users/alex/site-2', 1, 1, 1, 'home-a');
             INSERT INTO conversation_devices (conversation_id, device_id, cwd, attached_at) VALUES
               ('menu', 'cloud', NULL, 3), ('draft', 'laptop', '/Users/alex', 2);
             INSERT INTO port_forwards (id, user_id, listen_device_id, listen_port, connect_device_id, connect_address,
               enabled, created_at) VALUES ('models', 'alex', 'laptop', 8080, 'cloud', 'localhost:11434', 1, 1);
             INSERT INTO conversation_fork_operations (id, user_id, source_id, block_id, metadata) VALUES
               ('menu-fork', 'alex', 'menu', 'b1',
                '{\"title\":\"Fix the menu (Fork)\",\"target\":{\"kind\":\"project\",\"projectId\":\"site\"},\"attachedDevices\":[]}'),
               ('lost-fork', 'kim', 'lost', 'b1',
                '{\"title\":\"Plan (Fork)\",\"target\":{\"kind\":\"project\",\"projectId\":\"removed\"}}');
             INSERT INTO conversation_deletions (id, user_id, deleted_at) VALUES ('gone', 'alex', 2);
             INSERT INTO providers (id, owner_user_id, provider_type, credential_kind, label, config, created_at) VALUES
               ('codex', 'alex', 'codex', 'subscription', 'Codex', NULL, 1),
               ('claude', 'sam', 'claude-code', 'subscription', 'Claude', NULL, 1);
             INSERT INTO provider_credentials (provider_id, id, label, source, secret, version, updated_at, machine_id) VALUES
               ('codex', 'work', 'alex@example.com', 'login', x'00', 1, 1, NULL),
               ('claude', 'unused', 'kim@example.com', 'login', x'00', 1, 1, NULL),
               ('claude', 'home', 'sam@example.com', 'login', NULL, 1, 1, NULL),
               ('claude', 'team', 'team@example.com', 'login', NULL, 1, 1, 'own');
             INSERT INTO provider_share_keys (token_hash, id, provider_id, created_by, created_at, used_by, used_at) VALUES
               ('key-hash', 'key', 'codex', 'alex', 1, 'sam', 2);
             INSERT INTO schedules (id, conversation_id, name, trigger, time_zone, if_busy, prompt, paused, since,
               created_at, updated_at) VALUES
               ('daily', 'draft', 'Daily summary', '{}', 'UTC', 'queue', 'Sum up the day', 0, 1, 1, 1),
               ('weekly', 'budget', 'Weekly check', '{}', 'UTC', 'queue', 'Check the week', 0, 1, 1, 1);
             INSERT INTO saved_messages (id, conversation_id, project_id, saved_at, document) VALUES
               ('note', 'draft', NULL, 1, '{}'),
               ('pinned', NULL, 'site', 1, '{}');
             INSERT INTO usage_ledger (id, user_id, conversation_id, provider_id, model_id, ended_at) VALUES
               ('call-a', 'alex', 'gone', 'codex', 'gpt', 1),
               ('call-s', 'sam', 'budget', 'claude', 'opus', 1);
             INSERT INTO usage_costs (conversation_id, input_tokens, cache_write_tokens, cache_read_tokens,
               output_tokens, calls) VALUES ('gone', 1, 0, 0, 1, 1), ('budget', 1, 0, 0, 1, 1);
             UPDATE conversations SET cloud_reset_id = 'reset-1', context_version = 4, last_switch_revision = 2, last_switch =
               '{\"from\":{\"kind\":\"device\",\"deviceId\":\"laptop\",\"path\":\"/Users/alex\"},\"to\":{\"kind\":\"cloud\",\"path\":\"/home/jush/sessions/draft\"}}'
              WHERE id = 'draft';",
        )
        .unwrap();
    drop(connection);
    // Each database holds its own name, so a moved file shows where it came
    // from; the stray one belongs to no record.
    for file in [
        "conversations/draft.sqlite",
        "conversations/draft.sqlite-wal",
        "conversations/plan.sqlite",
        "conversations/gone.sqlite",
        "conversations/budget.sqlite",
        "conversations/stray.sqlite",
        "search/alex.sqlite",
        "search/sam.sqlite",
    ] {
        let path = data.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file).unwrap();
    }
    let wanted: Vec<String> = [
        "control account_machines own account tokyo none",
        "control account_machines shared subscriptions none 6",
        "control device_owners cloud alex hash-c",
        "control device_owners desktop sam hash-s",
        "control device_owners drawn kim none",
        "control device_owners drawn sam none",
        "control device_owners laptop alex hash-a",
        "control device_owners own sam none",
        "control device_owners shared alex hash-m",
        "control provider_share_keys key alex codex",
        "control schedule_owners daily alex",
        "control schedule_owners weekly sam",
        "file conversations/stray.sqlite = conversations/stray.sqlite",
        "file users/alex/conversations/draft.sqlite = conversations/draft.sqlite",
        "file users/alex/conversations/draft.sqlite-wal = conversations/draft.sqlite-wal",
        "file users/alex/conversations/gone.sqlite = conversations/gone.sqlite",
        "file users/alex/conversations/plan.sqlite = conversations/plan.sqlite",
        "file users/alex/core.sqlite",
        "file users/alex/product.sqlite",
        "file users/alex/search.sqlite = search/alex.sqlite",
        "file users/kim/core.sqlite",
        "file users/kim/product.sqlite",
        "file users/sam/conversations/budget.sqlite = conversations/budget.sqlite",
        "file users/sam/core.sqlite",
        "file users/sam/product.sqlite",
        "file users/sam/search.sqlite = search/sam.sqlite",
        "users/alex/core conversation_deletions gone",
        "users/alex/core conversation_devices draft laptop 2",
        "users/alex/core conversation_devices menu cloud 3",
        "users/alex/core conversation_fork_operations menu-fork {\"target\":{\"device\":\"laptop\",\"path\":\"/Users/alex/site\"}}",
        "users/alex/core conversations Plan cloud /home/jush/sessions/Plan",
        "users/alex/core conversations draft cloud /home/jush/sessions/draft {\"from\":{\"device\":\"laptop\",\"path\":\"/Users/alex\"},\"to\":{\"device\":\"cloud\",\"path\":\"/home/jush/sessions/draft\"}}",
        "users/alex/core conversations menu laptop /Users/alex/site-2 released",
        "users/alex/core device_notices draft cloud reset-1 4",
        "users/alex/core devices cloud Cloud linux server /home/jush 18446744073709551615",
        "users/alex/core devices laptop Alex's MacBook darwin automatic",
        "users/alex/core devices shared Subscriptions linux automatic accounts only",
        "users/alex/core plugin_values devices.draft {\"devices\":[{\"device\":\"laptop\",\"directory\":\"/Users/alex\"}]}",
        "users/alex/core plugin_values devices.menu {\"devices\":[{\"device\":\"cloud\"}]}",
        "users/alex/core plugin_values schedule.daily",
        "users/alex/core provider_credentials work",
        "users/alex/core providers codex",
        "users/alex/core usage_costs gone",
        "users/alex/core usage_ledger call-a",
        "users/alex/core user_preferences {\"resumeAtRetry\":true,\"commandLocale\":{\"timeZone\":\"Asia/Tokyo\",\"languages\":[\"ja-JP\"]}}",
        "users/alex/product conversations Plan Plan the launch",
        "users/alex/product conversations draft Draft the release notes",
        "users/alex/product conversations menu Fix the menu archived",
        "users/alex/product conversations menu-fork Fix the menu (Fork)",
        "users/alex/product devices cloud cloud 1 0 5",
        "users/alex/product devices laptop paired 1 apple 2 0 {\"conversations\":[]}",
        "users/alex/product directory_worktrees /Users/alex/site site-2",
        "users/alex/product port_forwards models laptop 8080 cloud localhost:11434 1",
        "users/alex/product projects site",
        "users/alex/product saved_messages note",
        "users/alex/product saved_messages pinned",
        "users/alex/product web_preferences {\"appearance\":{\"theme\":\"dark\"},\"shortcuts\":{\"mac\":{},\"pc\":{}},\"locale\":{\"timeZone\":\"Asia/Tokyo\",\"languages\":[\"ja-JP\"],\"language\":\"ja\"},\"storage\":{\"temporary\":{\"unusedDays\":7,\"maxBytes\":null},\"cache\":{\"unusedDays\":30,\"maxBytes\":null}}}",
        "users/alex/product workspaces home-a",
        "users/kim/core conversation_fork_operations lost-fork {\"target\":{\"device\":\"drawn\",\"path\":\"/home/jush/sessions/lost-fork\"}}",
        "users/kim/core devices drawn Cloud linux server /home/jush",
        "users/kim/product devices drawn cloud 1 0",
        "users/sam/core conversations budget drawn /home/jush/sessions/budget",
        "users/sam/core devices desktop Sam's PC windows automatic",
        "users/sam/core devices drawn Cloud linux server /home/jush",
        "users/sam/core devices own Account linux automatic accounts only",
        "users/sam/core plugin_values schedule.weekly",
        "users/sam/core provider_credentials home shared",
        "users/sam/core provider_credentials team own",
        "users/sam/core provider_credentials unused shared",
        "users/sam/core providers claude",
        "users/sam/core usage_costs budget",
        "users/sam/core usage_ledger call-s",
        "users/sam/product conversations budget Check the budget",
        "users/sam/product devices desktop paired 1 0",
        "users/sam/product devices drawn cloud 1 0",
        "users/sam/product workspaces home-s",
    ]
    .map(str::to_owned)
    .to_vec();
    let steps = Directory(data.path().to_owned());
    // The second run is a start after one that stopped before the control
    // database committed: the files moved, and a core was half written.
    for run in ["first", "again"] {
        let control = databases.path().join(format!("{run}.sqlite"));
        std::fs::copy(&before, &control).unwrap();
        let mut connection = Connection::open(&control).unwrap();
        migrate_control(&mut connection, &steps).unwrap();
        assert_eq!(split(&connection, data.path()), wanted, "{run} run");
        std::fs::write(data.path().join("users/alex/core.sqlite.writing"), "half").unwrap();
    }
}

#[test]
fn what_is_stored_under_the_earlier_names_takes_the_new_ones() {
    let shipped = include_str!("../../src/schema/control/from_0_1_65_dev_jush.sql");
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(shipped).unwrap();
    connection.pragma_update(None, "user_version", version_of(shipped)).unwrap();
    // The rows need no owner of their own.
    connection.pragma_update(None, "foreign_keys", false).unwrap();
    connection
        .execute_batch(
            "INSERT INTO devices (id, user_id, kind, name, platform, claimed_at, home, installed) VALUES
               ('cloud', 'u1', 'managed', 'Cloud', 'linux', 1, '/home/demi', '[]'),
               ('laptop', 'u1', 'user', 'Laptop', 'macos', 1, '/Users/alex',
                '[{\"package\":\"demi.browser\",\"name\":\"Chrome for Testing\"}]'),
               ('server', 'u1', 'user', 'Server', 'linux', 1, '/home/demi', '[]');
             INSERT INTO conversation_devices (conversation_id, device_id, attached_at, cwd) VALUES
               ('c1', 'cloud', 1, '/home/demi/sessions/c1'), ('c2', 'laptop', 1, '/Users/alex/demiurge'),
               ('c3', 'desktop', 1, 'C:\\Users\\alex\\.demi\\runner\\x\\scratch\\c3'),
               ('c4', 'server', 1, '/home/demi/app');
             INSERT INTO conversation_pins (conversation_id, id, device_id, path, pinned_at, text, read_at) VALUES
               ('c1', 1, 'cloud', '/home/demi/.demi/scratch/c1/plan.md', 1, 'Plan', 1),
               ('c2', 1, 'laptop', '/Users/alex/.demi/runner/x/scratch/c2/plan.md', 1, 'Plan', 1),
               ('c2', 2, 'laptop', '/Users/alex/app/.demi/workflows/review.yaml', 1, 'Review', 1);
             INSERT INTO schedules (id, conversation_id, name, trigger, time_zone, if_busy, prompt, paused, since, created_at, updated_at) VALUES
               ('s1', 'c2', 'Check the build', '{\"command\":\"test -f ~/.demi/runner/x/scratch/done && echo $DEMI_SCRATCH $DEMI_DEPLOY_HOST\"}',
                'UTC', 'queue', 'Ask demi about it', 0, 1, 1, 1);",
        )
        .unwrap();
    migrate_control_to(&mut connection, SHARED, None).unwrap();
    let homes = query(&connection, "SELECT home, installed FROM devices ORDER BY id", |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    });
    let cwds = query(&connection, "SELECT cwd FROM conversation_devices ORDER BY conversation_id", |row| row.get::<_, String>(0));
    let pins = query(&connection, "SELECT path FROM conversation_pins ORDER BY conversation_id, id", |row| {
        row.get::<_, String>(0)
    });
    let schedules = query(&connection, "SELECT trigger, prompt FROM schedules", |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    });
    assert_eq!(
        homes,
        vec![
            ("/home/jush".to_owned(), "[]".to_owned()),
            (
                "/Users/alex".to_owned(),
                "[{\"package\":\"jush.browser\",\"name\":\"Chrome for Testing\"}]".to_owned()
            ),
            ("/home/demi".to_owned(), "[]".to_owned()),
        ]
    );
    assert_eq!(
        cwds,
        vec![
            "/home/jush/sessions/c1".to_owned(),
            "/Users/alex/demiurge".to_owned(),
            "C:\\Users\\alex\\.jush\\runner\\x\\scratch\\c3".to_owned(),
            "/home/demi/app".to_owned(),
        ]
    );
    assert_eq!(
        pins,
        vec![
            "/home/jush/.jush/scratch/c1/plan.md".to_owned(),
            "/Users/alex/.jush/runner/x/scratch/c2/plan.md".to_owned(),
            "/Users/alex/app/.demi/workflows/review.yaml".to_owned(),
        ]
    );
    assert_eq!(
        schedules,
        vec![(
            "{\"command\":\"test -f ~/.jush/runner/x/scratch/done && echo $JUSH_SCRATCH $DEMI_DEPLOY_HOST\"}".to_owned(),
            "Ask demi about it".to_owned()
        )]
    );
}

#[test]
fn an_archived_conversation_takes_its_last_activity_as_its_archive_time() {
    let shipped = include_str!("../../src/schema/control/from_0_1_5979_port_forward_routes.sql");
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(shipped).unwrap();
    connection.pragma_update(None, "user_version", version_of(shipped)).unwrap();
    // The rows need no owner of their own.
    connection.pragma_update(None, "foreign_keys", false).unwrap();
    connection
        .execute_batch(
            "INSERT INTO conversations (id, user_id, workspace_id, title, title_origin, archived, pinned, sort_order, read_revision,
               target_kind, context_version, created_at, updated_at) VALUES
               ('active', 'u1', 'w1', 'Draft the release notes', 'user', 0, 0, 1, 0, 'cloud', 1, 1, 10),
               ('archived', 'u1', 'w1', 'Plan the launch', 'user', 1, 0, 2, 0, 'cloud', 1, 1, 20);",
        )
        .unwrap();
    migrate_control_to(&mut connection, SHARED, None).unwrap();
    let times = query(&connection, "SELECT id, archived_at FROM conversations ORDER BY id", |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
    });
    assert_eq!(times, vec![("active".to_owned(), None), ("archived".to_owned(), Some(20))]);
}

#[test]
fn a_conversations_work_loses_its_widget_tabs_and_keeps_the_others() {
    let shipped = include_str!("../../src/schema/control/from_0_1_5979.sql");
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(shipped).unwrap();
    connection.pragma_update(None, "user_version", version_of(shipped)).unwrap();
    // The rows need no conversation of their own.
    connection.pragma_update(None, "foreign_keys", false).unwrap();
    connection
        .execute_batch(
            r#"INSERT INTO conversation_panels VALUES
                 ('c1', 4, '{"tabs":[{"id":"t1","kind":"file","data":{"path":"a.md"}},{"id":"t2","kind":"widget","data":{"id":"w1","title":"Orders"}}],"retired":["t0"]}', 1),
                 ('c2', 2, '{"tabs":[{"id":"t1","kind":"file","data":{}}],"retired":[]}', 1);
               INSERT INTO shares (token, user_id, conversation_id, kind, block_id, title, taken_at) VALUES
                 ('s1', 'u1', 'c1', 'answer', 'b1', 'Orders', 1);"#,
        )
        .unwrap();
    migrate_control_to(&mut connection, SHARED, None).unwrap();
    let works = query(&connection, "SELECT conversation_id, revision, document FROM conversation_work ORDER BY 1", |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?))
    });
    assert_eq!(
        works,
        vec![
            ("c1".to_owned(), 5, r#"{"tabs":[{"id":"t1","kind":"file","data":{"path":"a.md"}}],"retired":["t0","t2"]}"#.to_owned()),
            ("c2".to_owned(), 2, r#"{"tabs":[{"id":"t1","kind":"file","data":{}}],"retired":[]}"#.to_owned()),
        ]
    );
    let shares = query(&connection, "SELECT token, kind, block_id FROM shares", |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
    });
    assert_eq!(shares, vec![("s1".to_owned(), "answer".to_owned(), "b1".to_owned())]);
}

#[test]
fn a_widget_keeps_its_title_in_place_of_its_file_name() {
    let shipped = include_str!("../../src/schema/control/from_0_1_5979.sql");
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(shipped).unwrap();
    connection.pragma_update(None, "user_version", version_of(shipped)).unwrap();
    // The rows need no user of their own.
    connection.pragma_update(None, "foreign_keys", false).unwrap();
    connection
        .execute_batch(
            r#"INSERT INTO plugin_values VALUES
                 ('u1', 'widget', 'w1', '{"number":1,"name":"Orders per week.html","frame":{}}', 2, '[]'),
                 ('u1', 'widget', 'w2', '{"number":2,"name":"widget-w2.html","frame":{}}', 1, '[]'),
                 ('u1', 'widget', 'w3', '{"number":3,"name":"widget-w2 sales.html","frame":{}}', 1, '[]'),
                 ('u1', 'widget', 'w4', '{"number":4,"name":"x","frame":{}}', 1, '[]'),
                 ('u1', 'widget', 'count', '2', 3, '[]'),
                 ('u1', 'web', 'w1', '{"name":"Kept.html"}', 1, '[]');"#,
        )
        .unwrap();
    migrate_control_to(&mut connection, SHARED, None).unwrap();
    let values = query(&connection, "SELECT plugin, key, document, revision FROM plugin_values ORDER BY 1, 2", |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?))
    });
    let value = |plugin: &str, key: &str, document: &str, revision: i64| {
        (plugin.to_owned(), key.to_owned(), document.to_owned(), revision)
    };
    assert_eq!(
        values,
        vec![
            value("web", "w1", r#"{"name":"Kept.html"}"#, 1),
            value("widget", "count", "2", 3),
            value("widget", "w1", r#"{"number":1,"frame":{},"title":"Orders per week"}"#, 3),
            value("widget", "w2", r#"{"number":2,"frame":{},"title":null}"#, 2),
            value("widget", "w3", r#"{"number":3,"frame":{},"title":"widget-w2 sales"}"#, 2),
            value("widget", "w4", r#"{"number":4,"frame":{},"title":null}"#, 2),
        ]
    );
}

#[test]
fn each_configuration_of_format_2_is_sealed_again_in_format_3() {
    /// A vault whose sealed values are their format's name: it seals one of
    /// format 2 again as format 3, leaves one of format 3, and cannot read
    /// any other.
    struct Formats;

    impl ControlSteps for Formats {
        fn data_directory(&self) -> &std::path::Path {
            std::path::Path::new("test")
        }

        fn provider_config(&self, id: &ProviderId, _: &str, _: &[u8]) -> Result<Vec<u8>, String> {
            Err(format!("entry {id} is no configuration of format 1"))
        }

        fn schedule_secret(&self, id: &str, _: &[u8]) -> Result<Vec<u8>, String> {
            Err(format!("schedule {id} has no secret here"))
        }

        fn provider_endpoint_on_device(
            &self,
            id: &ProviderId,
            _: &[u8],
            _: &dyn Fn(&str) -> bool,
        ) -> Result<Option<(String, Vec<u8>)>, String> {
            Err(format!("entry {id} is read by no earlier step here"))
        }

        fn provider_config_format_3(&self, id: &ProviderId, sealed: &[u8]) -> Result<Option<Vec<u8>>, String> {
            match sealed {
                b"format 2" => Ok(Some(b"format 3".to_vec())),
                b"format 3" => Ok(None),
                _ => Err(format!("entry {id} does not open")),
            }
        }

        fn credential_values(&self, _: &str, _: &str, id: &str, _: &[u8]) -> Result<Vec<u8>, String> {
            Err(format!("credential {id} is read by no later step here"))
        }

        fn schedule_plugin_secret(&self, _: &str, id: &str, _: &str, _: &[u8]) -> Result<Vec<u8>, String> {
            Err(format!("schedule {id} is read by no later step here"))
        }

        fn put_blob(&self, _: &str, _: Vec<u8>) -> Result<String, String> {
            Err("no later step here keeps a blob".to_owned())
        }
    }

    let shipped = include_str!("../../src/schema/control/from_0_1_5979_reply_block_shares.sql");
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(shipped).unwrap();
    connection.pragma_update(None, "user_version", version_of(shipped)).unwrap();
    connection
        .execute_batch(
            "INSERT INTO users (id, email, nickname, password_hash, role, created_at) VALUES ('alex', 'alex@example.com', 'Alex', 'x', 'master', 1);
             INSERT INTO providers (id, owner_user_id, provider_type, credential_kind, label, config, created_at) VALUES
               ('compatible', 'alex', 'openai', 'api_key', 'Compatible API', CAST('format 2' AS BLOB), 1),
               ('resealed', 'alex', 'openai', 'api_key', 'xAI', CAST('format 3' AS BLOB), 1),
               ('subscription', 'alex', 'codex', 'subscription', 'Codex', NULL, 1);",
        )
        .unwrap();
    migrate_control_to(&mut connection, SHARED, Some(&Formats)).unwrap();
    let configs = query(&connection, "SELECT id, CAST(config AS TEXT) FROM providers ORDER BY id", |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    });
    let formats = |id: &str, config: Option<&str>| (id.to_owned(), config.map(str::to_owned));
    assert_eq!(
        configs,
        vec![formats("compatible", Some("format 3")), formats("resealed", Some("format 3")), formats("subscription", None)]
    );
}

/// What the split left, one fact a line, sorted: the control database's
/// routing rows, each file below `data` with what it holds, and the records
/// of each user's core.
fn split(control: &Connection, data: &Path) -> Vec<String> {
    let mut facts = Vec::new();
    for (table, columns) in [
        ("account_machines", "device_id, kind, proxy_id, booted_at"),
        ("device_owners", "device_id, user_id, token_hash"),
        ("schedule_owners", "schedule_id, user_id"),
        ("provider_share_keys", "id, owner_id, provider_id"),
    ] {
        let rows = query(control, &format!("SELECT {columns} FROM {table}"), |row| {
            (0..columns.split(", ").count())
                .map(|index| {
                    Ok(match row.get::<_, rusqlite::types::Value>(index)? {
                        rusqlite::types::Value::Text(text) => text,
                        rusqlite::types::Value::Integer(number) => number.to_string(),
                        _ => "none".to_owned(),
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()
        });
        facts.extend(rows.into_iter().map(|row| format!("control {table} {}", row.join(" "))));
    }
    let left = query(
        control,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('devices', 'conversations', 'providers')",
        |row| row.get::<_, String>(0),
    );
    facts.extend(left.into_iter().map(|table| format!("control still holds {table}")));
    let mut files = Vec::new();
    below(data, data, &mut files);
    // A Cloud the split drew has an id of its own.
    let mut drawn = Vec::new();
    for file in files {
        let name = file.strip_prefix(data).unwrap().display().to_string();
        let tables: &[(&str, &str)] = if name.ends_with("core.sqlite") {
            &[
                (
                    "devices",
                    "concat_ws(' ', id, name, platform, route, home, report -> '$.instance', CASE accounts_only WHEN 1 THEN 'accounts only' END)",
                ),
                (
                    "conversations",
                    "concat_ws(' ', id, target_device_id, target_path, last_switch, CASE released WHEN 1 THEN 'released' END)",
                ),
                ("device_notices", "concat_ws(' ', conversation_id, device_id, id, revision)"),
                ("conversation_devices", "concat_ws(' ', conversation_id, device_id, reached_at)"),
                ("conversation_deletions", "id"),
                ("conversation_fork_operations", "id || ' ' || metadata"),
                ("providers", "id"),
                ("provider_credentials", "concat_ws(' ', id, device_id)"),
                ("plugin_values", "concat_ws(' ', key, CASE plugin WHEN 'devices' THEN document END)"),
                ("usage_ledger", "id"),
                ("usage_costs", "conversation_id"),
                ("user_preferences", "preferences"),
            ]
        } else if name.ends_with("product.sqlite") {
            &[
                ("devices", "concat_ws(' ', id, origin, added_at, logo, mark_number, ephemeral, booted_at, storage)"),
                ("workspaces", "id"),
                (
                    "port_forwards",
                    "concat_ws(' ', id, listen_device_id, listen_port, connect_device_id, connect_address, enabled)",
                ),
                ("projects", "id"),
                ("directory_worktrees", "path || ' ' || name"),
                ("conversations", "concat_ws(' ', id, title, CASE WHEN archived_at IS NOT NULL THEN 'archived' END)"),
                ("saved_messages", "id"),
                ("web_preferences", "preferences"),
            ]
        } else {
            &[]
        };
        if !tables.is_empty() {
            let database = Connection::open(&file).unwrap();
            let owner = name.trim_end_matches(".sqlite");
            if owner.ends_with("core") {
                drawn.extend(query(&database, "SELECT id FROM devices WHERE length(id) = 36", |row| row.get::<_, String>(0)));
            }
            for (table, facts_of) in tables {
                let rows = query(&database, &format!("SELECT {facts_of} FROM {table}"), |row| row.get::<_, String>(0));
                facts.extend(rows.into_iter().map(|row| format!("{owner} {table} {row}")));
            }
            facts.push(format!("file {name}"));
        } else {
            facts.push(format!("file {name} = {}", std::fs::read_to_string(&file).unwrap()));
        }
    }
    for fact in &mut facts {
        for id in &drawn {
            *fact = fact.replace(id, "drawn");
        }
    }
    facts.sort();
    facts
}

/// Every file below `directory`, `root` included.
fn below(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            below(root, &path, files);
        } else {
            files.push(path);
        }
    }
}

fn every_step_leads_to_the_current_schema(kind: DatabaseKind) {
    let fresh = Connection::open_in_memory().unwrap();
    fresh.execute_batch(current(kind)).unwrap();
    let wanted = shape(&fresh);
    let mut failures = Vec::new();
    for (index, sql) in history(kind).into_iter().enumerate() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection.pragma_update(None, "foreign_keys", true).unwrap();
        connection.execute_batch(sql).unwrap();
        connection.pragma_update(None, "user_version", version_of(sql)).unwrap();
        if let Err(error) = migrate(kind, &mut connection) {
            failures.push(format!("step {index} ({}): {error}", version_of(sql)));
            continue;
        }
        let got = shape(&connection);
        let missing: Vec<&String> = wanted.iter().filter(|line| !got.contains(line)).collect();
        let extra: Vec<&String> = got.iter().filter(|line| !wanted.contains(line)).collect();
        if !missing.is_empty() || !extra.is_empty() {
            failures.push(format!(
                "step {index} ({}) differs from a new database\n  lacks: {missing:#?}\n  has besides: {extra:#?}",
                version_of(sql)
            ));
        }
    }
    assert!(failures.is_empty(), "{kind:?}:\n{}", failures.join("\n"));
}

/// What SQLite reports of the database's schema, one fact a line: each
/// table's columns, keys and `STRICT`, each index with its columns'
/// collations, each trigger and view. A `CHECK`, and the collation of a
/// column no index covers, live only in the table's text, which differs
/// between a table a migration altered and one made new, so they are left
/// out.
fn shape(connection: &Connection) -> Vec<String> {
    let mut lines = Vec::new();
    let objects: Vec<(String, String, String, Option<String>)> = query(
        connection,
        "SELECT type, name, tbl_name, sql FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    );
    for (kind, name, table, sql) in objects {
        match kind.as_str() {
            "table" => {
                let strict: bool = connection
                    .query_row("SELECT strict FROM pragma_table_list WHERE name = ?1", [&name], |row| row.get(0))
                    .unwrap();
                lines.push(format!("table {name} strict={strict}"));
                lines.extend(query(
                    connection,
                    &format!("SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo('{name}')"),
                    |row| {
                        Ok(format!(
                            "table {name} column {} {} not_null={} default={:?} key={} hidden={}",
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, bool>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, i64>(5)?,
                        ))
                    },
                ));
                // A key of several columns is one line, its columns in order.
                lines.extend(query(
                    connection,
                    &format!(
                        "SELECT \"table\", group_concat(\"from\", ',' ORDER BY seq), group_concat(ifnull(\"to\", '?'), ',' ORDER BY seq),
                           on_update, on_delete, \"match\"
                         FROM pragma_foreign_key_list('{name}') GROUP BY id"
                    ),
                    |row| {
                        Ok(format!(
                            "table {name} key ({}) references {} ({}) on_update={} on_delete={} match={}",
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                        ))
                    },
                ));
                // Each index with its columns' order and collations, which
                // a column's own collation gives an index on it. One that
                // SQLite makes for a table's own constraint has no text and
                // a name of its choosing, so it is named by its origin.
                for (index, unique, origin) in query(
                    connection,
                    &format!("SELECT name, \"unique\", origin FROM pragma_index_list('{name}')"),
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?, row.get::<_, String>(2)?)),
                ) {
                    let columns = query(
                        connection,
                        &format!("SELECT name, \"desc\", coll FROM pragma_index_xinfo('{index}') WHERE key ORDER BY seqno"),
                        |row| Ok(format!("{:?} desc={} {}", row.get::<_, Option<String>>(0)?, row.get::<_, bool>(1)?, row.get::<_, String>(2)?)),
                    );
                    let named = if origin == "c" { index } else { format!("({origin})") };
                    lines.push(format!("table {name} index {named} unique={unique} on {columns:?}"));
                }
            }
            _ => lines.push(format!("{kind} {name} on {table}: {}", normalized(sql.as_deref().unwrap_or("")))),
        }
    }
    lines.sort();
    lines
}

/// `sql` with its whitespace and its identifiers' quotes made uniform, as
/// a table's rename leaves the statements that name it; a string literal
/// stays as it is.
fn normalized(sql: &str) -> String {
    let (mut out, mut literal, mut space) = (String::new(), false, false);
    for character in sql.chars() {
        if literal {
            out.push(character);
            literal = character != '\'';
            continue;
        }
        match character {
            '\'' => {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                literal = true;
                out.push(character);
            }
            '"' => {}
            character if character.is_whitespace() => space = true,
            character => {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                out.push(character);
            }
        }
    }
    out
}

fn query<T>(connection: &Connection, sql: &str, row: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>) -> Vec<T> {
    connection.prepare(sql).unwrap().query_map([], row).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

