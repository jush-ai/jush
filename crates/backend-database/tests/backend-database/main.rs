//! The databases' migrations: the crate's test binary. Every step of each
//! database's history, taken from an empty database of its schema, must
//! leave the database a new one of the current schema would be, so that a
//! server that upgraded and one installed afresh hold the same tables.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use jush_backend_database::accounts::{PasswordHash, TokenHash};
use jush_backend_database::control::ControlService;
use jush_backend_database::delegation::{Caller, Closing, Dispatch, End, Invocation, Membership, Opening};
use jush_backend_database::conversation_index::{ConversationStart, SwitchEnds, SwitchWrite};
use jush_backend_database::conversations::{ConversationBlobs, ConversationStores};
use jush_backend_database::legacy_subagents::{ExtractionSummary, extract_legacy_subagents};
use jush_backend_database::providers::ResealSealed;
use jush_backend_database::publications::{NewVersion, PublicationRecord, Published, PublishedFile};
use jush_backend_database::subagent_conversations::{
    NewSubagentConversation, SubagentOutcome, SubagentSetupUpdate,
};
use jush_backend_database::testing::{current, history, migrate, migrate_control, version_of};
use jush_backend_database::usage::UsageRow;
use jush_backend_database::{DatabaseKind, Selection};
use jush_runner_protocol::wire::RunnerPlatform;
use jush_shared_types::{BlobRef, BlockId, Clock, SystemClock, Timestamp, TokenUsage, WorkflowChoice};
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::{ConversationId, ProjectId, ProviderId, PublicationId, PublicationKey};
use jush_web_api_protocol::text::EmailAddress;
use rusqlite::{Connection, params};
use uuid::Uuid;

#[test]
fn every_step_of_the_control_history_leads_to_the_current_schema() {
    every_step_leads_to_the_current_schema(DatabaseKind::Control);
}

#[test]
fn every_step_of_the_conversation_history_leads_to_the_current_schema() {
    every_step_leads_to_the_current_schema(DatabaseKind::Conversation);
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
    migrate(DatabaseKind::Control, &mut connection).unwrap();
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
    migrate(DatabaseKind::Control, &mut connection).unwrap();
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
    migrate(DatabaseKind::Control, &mut connection).unwrap();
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
    migrate(DatabaseKind::Control, &mut connection).unwrap();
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

    impl ResealSealed for Formats {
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
    migrate_control(&mut connection, &Formats).unwrap();
    let configs = query(&connection, "SELECT id, CAST(config AS TEXT) FROM providers ORDER BY id", |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    });
    let formats = |id: &str, config: Option<&str>| (id.to_owned(), config.map(str::to_owned));
    assert_eq!(
        configs,
        vec![formats("compatible", Some("format 3")), formats("resealed", Some("format 3")), formats("subscription", None)]
    );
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

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("jush-{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct EmptyBlobs;

impl ConversationBlobs for EmptyBlobs {
    fn read(&self, _: &ConversationId, _: &BlobRef) -> Result<Option<Bytes>, String> {
        Ok(None)
    }
}

struct KeepSeals;

impl ResealSealed for KeepSeals {
    fn provider_config(&self, _: &ProviderId, _: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
        Ok(sealed.to_vec())
    }

    fn schedule_secret(&self, _: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
        Ok(sealed.to_vec())
    }

    fn provider_endpoint_on_device(
        &self,
        _: &ProviderId,
        _: &[u8],
        _: &dyn Fn(&str) -> bool,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        Ok(None)
    }

    fn provider_config_format_3(&self, _: &ProviderId, _: &[u8]) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
}

fn new_conv_id() -> ConversationId {
    ConversationId::try_from(Uuid::new_v4().to_string()).unwrap()
}

fn dispatch(caller: ConversationId, round: Option<u64>, block: &str) -> Dispatch {
    Dispatch {
        scope: Membership::Private,
        invocation: Invocation { job: caller.to_string(), id: Uuid::new_v4().to_string() },
        caller: Caller { conversation: caller, round, origin: Some(BlockId::try_from(block).unwrap()) },
        prompt: jush_shared_types::QueuedMessage {
            id: jush_shared_types::TurnId::dispatch(&Uuid::new_v4().to_string()),
            content: vec![jush_shared_types::UserContentBlock::Text { text: "Review the draft.".to_owned() }],
            comments: Vec::new(),
            schedule: None,
        },
    }
}

fn new_subagent_input(
    id: ConversationId,
    owner: jush_web_api_protocol::ids::UserId,
    workspace: jush_web_api_protocol::ids::WorkspaceId,
    title: &str,
    target: Selection,
    root: ConversationId,
    spawner: ConversationId,
    project_id: Option<ProjectId>,
) -> NewSubagentConversation {
    NewSubagentConversation {
        id,
        owner,
        workspace,
        title: title.to_owned(),
        target,
        model: None,
        workflow: WorkflowChoice::Default,
        dispatch: dispatch(spawner.clone(), (root != spawner).then_some(1), "blk-start-1"),
        root_conversation_id: Some(root),
        project_id,
        workflow_id: None,
        max_live: None,
        forked_from_number: None,
        profile: Some("review".to_owned()),
        can_spawn: true,
        web_search: true,
        context_limit: Some(64_000),
        instructions: Some("Check edge cases.".to_owned()),
    }
}

#[test]
fn subagent_conversations_number_hide_from_lists_reopen_reconcile_and_cascade_delete() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let dir = TempDir::new("subagent-lifecycle");
        let control = ControlService::open(
            &dir.0.join("control.sqlite"),
            Arc::new(SystemClock),
            Arc::new(KeepSeals),
        )
        .await
        .unwrap();

        let user = control
            .create_master(
                "Alex".to_owned(),
                EmailAddress::try_from("alex@example.com".to_owned()).unwrap(),
                PasswordHash::parse("$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA".to_owned()).unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        let workspace = control
            .create_workspace(user.id.clone(), "Default".to_owned())
            .await
            .unwrap();
        let device = control
            .create_device(
                user.id.clone(),
                "Laptop".to_owned(),
                RunnerPlatform::Darwin,
                TokenHash::of("test-device-token-1"),
                false,
                false,
            )
            .await
            .unwrap();
        let project_id = ProjectId::try_from(Uuid::new_v4().to_string()).unwrap();
        let _ = control
            .create_project(
                project_id.clone(),
                user.id.clone(),
                workspace.id.clone(),
                device.id.clone(),
                "/Users/alex/demo".to_owned(),
            )
            .await
            .unwrap();

        let proj_target = ConversationTarget::Project {
            project_id: project_id.clone(),
        };
        let proj_selection = Selection::Project {
            project_id: project_id.clone(),
            device_id: device.id.clone(),
            path: "/Users/alex/demo".to_owned(),
            worktree: None,
        };

        // Two root conversations in the same project share one numbering sequence.
        let root_a = new_conv_id();
        let root_b = new_conv_id();
        let mut start_a = ConversationStart::in_workspace(workspace.id.clone());
        start_a.target = proj_target.clone();
        control
            .create_conversation(user.id.clone(), root_a.clone(), start_a.clone())
            .await
            .unwrap();
        control
            .create_conversation(user.id.clone(), root_b.clone(), start_a)
            .await
            .unwrap();

        // Two non-project conversations each number independently from #1.
        let root_c = new_conv_id();
        let root_d = new_conv_id();
        control
            .create_conversation(
                user.id.clone(),
                root_c.clone(),
                ConversationStart::in_workspace(workspace.id.clone()),
            )
            .await
            .unwrap();
        control
            .create_conversation(
                user.id.clone(),
                root_d.clone(),
                ConversationStart::in_workspace(workspace.id.clone()),
            )
            .await
            .unwrap();

        let assignments = control.assignments();
        let start_job = async |caller: &ConversationId| {
            control.record_running_job(caller.to_string(), "1".try_into().unwrap(), device.id.clone(), caller.clone(), jush_device_interface::JobDispatch::Sent, None)
                .await.unwrap();
        };
        for caller in [&root_a, &root_b, &root_c, &root_d] { start_job(caller).await; }
        let unwrap_created = |res: jush_backend_database::subagent_conversations::SubagentCreation| match res {
            jush_backend_database::subagent_conversations::SubagentCreation::Created(_, rec) => rec,
            other => panic!("expected Created, got {other:?}"),
        };

        let sub_a1 = new_conv_id();
        let sub_b1 = new_conv_id();
        let sub_a2_grandchild = new_conv_id();
        let rec_a1 = unwrap_created(
            assignments
                .create_subagent_conversation(new_subagent_input(
                    sub_a1.clone(),
                    user.id.clone(),
                    workspace.id.clone(),
                    "Audit parser",
                    proj_selection.clone(),
                    root_a.clone(),
                    root_a.clone(),
                    Some(project_id.clone()),
                ))
                .await
                .unwrap(),
        );
        let rec_b1 = unwrap_created(
            assignments
                .create_subagent_conversation(new_subagent_input(
                    sub_b1.clone(),
                    user.id.clone(),
                    workspace.id.clone(),
                    "Check build",
                    proj_selection.clone(),
                    root_b.clone(),
                    root_b.clone(),
                    Some(project_id.clone()),
                ))
                .await
                .unwrap(),
        );
        start_job(&sub_a1).await;
        let rec_a2 = unwrap_created(
            assignments
                .create_subagent_conversation(new_subagent_input(
                    sub_a2_grandchild.clone(),
                    user.id.clone(),
                    workspace.id.clone(),
                    "Nested review",
                    proj_selection.clone(),
                    root_a.clone(),
                    sub_a1.clone(),
                    Some(project_id.clone()),
                ))
                .await
                .unwrap(),
        );
        assert_eq!((rec_a1.number, rec_b1.number, rec_a2.number), (1, 2, 3));

        // Non-project roots allocate independent #1 numbers.
        let sub_c1 = new_conv_id();
        let sub_d1 = new_conv_id();
        let rec_c1 = unwrap_created(
            assignments
                .create_subagent_conversation(new_subagent_input(
                    sub_c1.clone(),
                    user.id.clone(),
                    workspace.id.clone(),
                    "Cloud task C",
                    Selection::Cloud { path: None },
                    root_c.clone(),
                    root_c.clone(),
                    None,
                ))
                .await
                .unwrap(),
        );
        let rec_d1 = unwrap_created(
            assignments
                .create_subagent_conversation(new_subagent_input(
                    sub_d1.clone(),
                    user.id.clone(),
                    workspace.id.clone(),
                    "Cloud task D",
                    Selection::Cloud { path: None },
                    root_d.clone(),
                    root_d.clone(),
                    None,
                ))
                .await
                .unwrap(),
        );
        assert_eq!((rec_c1.number, rec_d1.number), (1, 1));

        // Moving root_c (which already has #1) into project_id and spawning again
        // advances beyond both counters so no duplicate #1 can occur under root_c.
        let old = control.conversation(root_c.clone()).await.unwrap().unwrap().target;
        let from = control.execution_target(user.id.clone(), root_c.clone(), old.clone()).await.unwrap();
        let switched = control.switch_conversation_target(
            root_c.clone(), old, from, proj_target, SwitchEnds { departed: None, arriving: Some(device.id.clone()) },
        ).await.unwrap();
        assert!(matches!(switched, SwitchWrite::Switched { .. }));
        let sub_c2 = new_conv_id();
        let rec_c2 = unwrap_created(
            assignments
                .create_subagent_conversation(new_subagent_input(
                    sub_c2.clone(),
                    user.id.clone(),
                    workspace.id.clone(),
                    "In-project task C2",
                    proj_selection.clone(),
                    root_c.clone(),
                    root_c.clone(),
                    Some(project_id.clone()),
                ))
                .await
                .unwrap(),
        );
        assert_eq!(rec_c2.number, 4);

        // Every conversation includes subagents, by the title each was given.
        let every = control.every_conversation(user.id.clone()).await.unwrap();
        let titled = |id: &ConversationId| every.iter().find(|named| named.id == *id).and_then(|named| named.title.as_deref());
        assert_eq!(titled(&sub_a1), Some("Audit parser"));
        assert_eq!(titled(&sub_c1), Some("Cloud task C"));

        // Subagents stay hidden from sidebar lists while directly fetchable by id.
        let listed_ids: HashSet<_> = control
            .conversations(user.id.clone(), None)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(listed_ids.len(), 4);
        assert!(listed_ids.contains(&root_a));
        assert!(!listed_ids.contains(&sub_a1));
        assert!(!listed_ids.contains(&sub_c1));

        // workspace_conversations returns all conversations (roots + subagents) for workspace deletion.
        let ws_ids = control
            .workspace_conversations(user.id.clone(), workspace.id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ws_ids.len(), 10);
        assert!(control.conversation(sub_a1.clone()).await.unwrap().is_some());

        // Depth tracks spawner chain: root = 0, child = 1, grandchild = 2.
        assert_eq!(control.subagent_depth(root_a.clone()).await.unwrap(), 0);
        assert_eq!(control.subagent_depth(sub_a1.clone()).await.unwrap(), 1);
        assert_eq!(control.subagent_depth(sub_a2_grandchild.clone()).await.unwrap(), 2);

        // Stop an assignment before the member is reused.
        let ended = assignments
            .finish_rounds(vec![Closing { id: rec_a1.id(), end: End::Interrupted }])
            .await.unwrap().pop().unwrap().member;
        assert!(!ended.is_running());
        assert_eq!(ended.outcome, Some(SubagentOutcome::Aborted));

        // Spawning from an already-ended subagent is rejected atomically.
        let late_grandchild = new_conv_id();
        let late = assignments
            .create_subagent_conversation(new_subagent_input(
                late_grandchild,
                user.id.clone(),
                workspace.id.clone(),
                "Too late",
                proj_selection.clone(),
                root_a.clone(),
                sub_a1.clone(),
                Some(project_id.clone()),
            ))
            .await
            .unwrap();
        assert!(matches!(
            late,
            jush_backend_database::subagent_conversations::SubagentCreation::SpawnerEnded
        ));

        let reopened = match assignments
            .reopen_subagent_conversation(
                ended.id(),
                Opening::Dispatch {
                    role: ended.role.clone(),
                    request: dispatch(root_a.clone(), None, "blk-reopen-2"),
                    max_live: None,
                    update: SubagentSetupUpdate {
                        profile: Some("review".to_owned()),
                        can_spawn: false,
                        web_search: false,
                        context_limit: Some(32_000),
                        instructions: Some("Second pass.".to_owned()),
                        model: None,
                    },
                },
            )
            .await
            .unwrap()
        {
            jush_backend_database::subagent_conversations::ReopenSubagent::Reopened(sub) => sub,
            other => panic!("expected Reopened, got {other:?}"),
        };
        assert!(reopened.is_running());
        assert_eq!(reopened.round, 2);
        assert_eq!(
            reopened.caller.as_ref().and_then(|c| c.origin.as_ref()).map(BlockId::as_str),
            Some("blk-reopen-2")
        );

        // Startup stale reconciliation aborts every running subagent not in keep_running
        // and persists completion wakes for their spawners.
        let keep = HashSet::from([sub_b1.clone()]);
        let abandoned = control.live_subagents_for_user(user.id.clone()).await.unwrap().into_iter()
            .filter(|m| !keep.contains(&m.conversation_id))
            .map(|m| Closing { id: m.id(), end: End::Interrupted }).collect();
        let stale = assignments.finish_rounds(abandoned).await.unwrap();
        let stale_ids: HashSet<_> = stale.into_iter().map(|s| s.member.conversation_id).collect();
        assert!(stale_ids.contains(&sub_a1));
        assert!(stale_ids.contains(&sub_a2_grandchild));
        assert!(!stale_ids.contains(&sub_b1));
        let b1_after = control.subagent_conversation(sub_b1.clone()).await.unwrap().unwrap();
        assert!(b1_after.is_running());
        let handoffs = control.assignments().handoffs(user.id.clone()).await.unwrap();
        let report = handoffs.iter().find(|h| h.child == sub_a1).unwrap();
        assert!(assignments.pending_report(report).await.unwrap().is_some());

        for caller in [&root_a, &root_b, &root_c, &root_d, &sub_a1] {
            control.end_running_job(caller.to_string()).await.unwrap();
        }

        // Moving root_b to another workspace takes its subagent along cleanly.
        let workspace_2 = control
            .create_workspace(user.id.clone(), "Second".to_owned())
            .await
            .unwrap();
        let moved = control
            .move_to_workspace(
                user.id.clone(),
                workspace_2.id.clone(),
                vec![root_b.clone()],
                Vec::new(),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(moved.conversations.contains(&root_b));
        let sub_b1_conv = control.conversation(sub_b1.clone()).await.unwrap().unwrap();
        assert_eq!(sub_b1_conv.workspace, workspace_2.id);
        let sub_b1_meta = control.subagent_conversation(sub_b1.clone()).await.unwrap().unwrap();
        assert_ne!(sub_b1_meta.project_id, Some(project_id.clone()));

        // Deleting root_a atomically deletes its subagents in the same transaction.
        let deleted = control
            .delete_conversation_with_subagents(user.id.clone(), root_a.clone(), None,
                control.deletion_survivors(root_a.clone()).await.unwrap(), Vec::new())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(deleted.id, root_a);
        assert_eq!(deleted.subagents.len(), 2);
        assert!(control.conversation(sub_a1.clone()).await.unwrap().is_none());
        assert!(control.conversation(sub_a2_grandchild.clone()).await.unwrap().is_none());

        // project_conversations excludes subagents so project deletion never permanently archives them.
        let proj_convs = control
            .project_conversations(user.id.clone(), project_id.clone())
            .await
            .unwrap();
        assert!(!proj_convs.contains(&sub_c2));
        assert!(control.subagent_conversation(sub_a1).await.unwrap().is_none());
        assert!(control.conversation(sub_b1).await.unwrap().is_some());

        control.close().await.unwrap();
    });
}

#[test]
fn legacy_subagents_extract_idempotently_and_remap_usage() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let dir = TempDir::new("legacy-extract");
        let conv_dir = dir.0.join("conversations");
        let control = ControlService::open(
            &dir.0.join("control.sqlite"),
            Arc::new(SystemClock),
            Arc::new(KeepSeals),
        )
        .await
        .unwrap();
        let stores = ConversationStores::open(
            conv_dir.clone(),
            NonZeroUsize::new(8).unwrap(),
            Arc::new(EmptyBlobs),
        )
        .await
        .unwrap();

        let user = control
            .create_master(
                "Alex".to_owned(),
                EmailAddress::try_from("alex@example.com".to_owned()).unwrap(),
                PasswordHash::parse("$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA".to_owned()).unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        let workspace = control
            .create_workspace(user.id.clone(), "Default".to_owned())
            .await
            .unwrap();
        let device = control
            .create_device(
                user.id.clone(),
                "Laptop".to_owned(),
                RunnerPlatform::Darwin,
                TokenHash::of("test-device-token-2"),
                false,
                false,
            )
            .await
            .unwrap();
        let project_id = ProjectId::try_from(Uuid::new_v4().to_string()).unwrap();
        let _ = control
            .create_project(
                project_id.clone(),
                user.id.clone(),
                workspace.id.clone(),
                device.id.clone(),
                "/Users/alex/demo".to_owned(),
            )
            .await
            .unwrap();

        let mut start = ConversationStart::in_workspace(workspace.id.clone());
        start.target = ConversationTarget::Project {
            project_id: project_id.clone(),
        };
        let parent_a = new_conv_id();
        let parent_b = new_conv_id();
        control
            .create_conversation(user.id.clone(), parent_a.clone(), start.clone())
            .await
            .unwrap();
        control
            .create_conversation(user.id.clone(), parent_b.clone(), start)
            .await
            .unwrap();

        let child_a1_node = Uuid::new_v4().to_string();
        let child_a2_node = Uuid::new_v4().to_string();
        let child_b1_node = Uuid::new_v4().to_string();
        let side_node = Uuid::new_v4().to_string();

        // Seed parent_a.sqlite with root (#0), a side question (NULL), and two legacy subagents (#1, #2).
        {
            let path_a = conv_dir.join(format!("{}.sqlite", parent_a.as_str().to_ascii_lowercase()));
            let conn = Connection::open(&path_a).unwrap();
            conn.execute_batch(current(DatabaseKind::Conversation)).unwrap();
            conn.pragma_update(None, "user_version", version_of(current(DatabaseKind::Conversation)))
                .unwrap();
            conn.pragma_update(None, "foreign_keys", true).unwrap();
            let root_id = parent_a.as_str();
            let empty_state = "{}";
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, delivered, state, output_revision, leaf, web_search)
                 VALUES (?1, 0, NULL, '', 1, 1000, 1, 0, ?2, 0, 0, 1)",
                params![root_id, empty_state],
            )
            .unwrap();
            // Side question on root must survive extraction untouched.
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, delivered, state, output_revision, web_search)
                 VALUES (?1, NULL, ?2, 'Side Q', 1, 1005, 0, 0, ?3, 0, 1)",
                params![side_node, root_id, empty_state],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO side_questions (node_id, block_id, start_offset, end_offset, quote, question, asked_at)
                 VALUES (?1, 'blk-root-0', 0, 4, 'test', 'Why?', 1005)",
                params![side_node],
            )
            .unwrap();
            // Legacy subagent #1 (completed) and #2 (forked from #1, still open -> becomes aborted).
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, profile, instructions, round, started_at, can_spawn, closed_phase, closed_at, delivered, state, output_revision, leaf, web_search)
                 VALUES (?1, 1, ?2, 'Review code', 'review', 'Be strict', 1, 1010, 0, 'completed', 1020, 1, ?3, 1, 0, 1)",
                params![child_a1_node, root_id, empty_state],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, profile, round, started_at, can_spawn, delivered, state, output_revision, forked_from, leaf, web_search)
                 VALUES (?1, 2, ?2, 'Follow-up check', 'review', 1, 1030, 0, 0, ?3, 0, 1, 0, 0)",
                params![child_a2_node, child_a1_node, empty_state],
            )
            .unwrap();
            // Populate blocks, contents, block_contents, path_runs, block_blobs, attachments, block_attachments, command_outputs for child #1.
            let hash = [7u8; 32];
            conn.execute("INSERT INTO contents (id, hash, bytes) VALUES (1, ?1, ?2)", params![&hash[..], b"hello".as_slice()])
                .unwrap();
            conn.execute(
                "INSERT INTO blocks (record, node_id, idx, format, type, id, command, forkable, outside_turn, resumed, body)
                 VALUES (10, ?1, 0, 21, 'text', 'blk-a1-0', '12', 1, 0, 0, ?2)",
                params![child_a1_node, b"{}".as_slice()],
            )
            .unwrap();
            conn.execute("INSERT INTO block_contents (record, content) VALUES (10, 1)", [])
                .unwrap();
            conn.execute(
                "INSERT INTO path_runs (node_id, start, first, length, source) VALUES (?1, 0, 0, 1, NULL)",
                params![child_a1_node],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO block_blobs (node_id, idx, blob) VALUES (?1, 0, 'blob-sha-1')",
                params![child_a1_node],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO attachments (number, name, media_type, size, blob, node_id) VALUES (1, 'report.txt', 'text/plain', 5, 'blob-sha-1', ?1)",
                params![root_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO block_attachments (node_id, idx, attachment) VALUES (?1, 0, 1)",
                params![child_a1_node],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO command_outputs (command_id, ended_at, blob, title) VALUES ('12', 1015, 'blob-cmd-1', 'Run tests')",
                [],
            )
            .unwrap();
            // Root block so parent_a isn't empty.
            conn.execute(
                "INSERT INTO blocks (record, node_id, idx, format, type, id, forkable, outside_turn, resumed, body)
                 VALUES (1, ?1, 0, 21, 'text', 'blk-root-0', 1, 0, 0, ?2)",
                params![root_id, b"{}".as_slice()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO path_runs (node_id, start, first, length, source) VALUES (?1, 0, 0, 1, NULL)",
                params![root_id],
            )
            .unwrap();
        }

        // Seed parent_b.sqlite with 1 legacy subagent #1 (collides with parent_a's #1 in the same project).
        {
            let path_b = conv_dir.join(format!("{}.sqlite", parent_b.as_str().to_ascii_lowercase()));
            let conn = Connection::open(&path_b).unwrap();
            conn.execute_batch(current(DatabaseKind::Conversation)).unwrap();
            conn.pragma_update(None, "user_version", version_of(current(DatabaseKind::Conversation)))
                .unwrap();
            conn.pragma_update(None, "foreign_keys", true).unwrap();
            let empty_state = "{}";
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, delivered, state, output_revision, web_search)
                 VALUES (?1, 0, NULL, '', 1, 2000, 1, 0, ?2, 0, 1)",
                params![parent_b.as_str(), empty_state],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, closed_phase, closed_at, delivered, state, output_revision, web_search)
                 VALUES (?1, 1, ?2, 'Other subagent', 1, 2010, 0, 'completed', 2020, 1, ?3, 0, 1)",
                params![child_b1_node, parent_b.as_str(), empty_state],
            )
            .unwrap();
        }

        // Record legacy usage on (parent_a, agent = 1).
        let now = SystemClock.now();
        control
            .append_usage(UsageRow {
                user: user.id.clone(),
                conversation: parent_a.clone(),
                agent: Some(1),
                turn: Some("turn-1".to_owned()),
                purpose: "turn",
                provider: ProviderId::try_from("openai").unwrap(),
                account: None,
                model: "gpt-5".to_owned(),
                request: "req-legacy-1".to_owned(),
                vendor_id: None,
                usage: Some(TokenUsage {
                    input_tokens: 1_000,
                    output_tokens: 200,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                }),
                cache_write_1h_tokens: 0,
                outcome: "answered".to_owned(),
                quota: None,
                started_at: now,
                ended_at: now,
                media_seconds: None,
                cost: None,
                media_digest: None,
                price: None,
                system_hash: None,
                tools_hash: None,
                new_prompt: true,
            })
            .await
            .unwrap();

        // Also add a current-schema conversation WITHOUT legacy subagents and a
        // corrupt sqlite file: neither should be counted as pending in `update::due`.
        let clean_conv = new_conv_id();
        control
            .create_conversation(
                user.id.clone(),
                clean_conv.clone(),
                ConversationStart::in_workspace(workspace.id.clone()),
            )
            .await
            .unwrap();
        let clean_path = conv_dir.join(format!("{}.sqlite", clean_conv.as_str().to_ascii_lowercase()));
        {
            let conn = Connection::open(&clean_path).unwrap();
            conn.execute_batch(current(DatabaseKind::Conversation)).unwrap();
            conn.pragma_update(None, "user_version", version_of(current(DatabaseKind::Conversation)))
                .unwrap();
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, delivered, state, output_revision, leaf, web_search)
                 VALUES (?1, 0, NULL, '', 1, 1, 1, 0, '{}', 0, 0, 1)",
                [clean_conv.as_str()],
            )
            .unwrap();
        }
        let unreadable_path = conv_dir.join(format!("{}.sqlite", new_conv_id().as_str().to_ascii_lowercase()));
        std::fs::write(&unreadable_path, b"not a sqlite file").unwrap();

        // Before extraction, `update::due` counts ONLY the 2 legacy parents (not
        // the clean conversation or the unreadable file).
        let control_path = dir.0.join("control.sqlite");
        let due_before = jush_backend_database::update::due(&control_path, &conv_dir)
            .unwrap()
            .expect("legacy extraction should report due work");
        assert!(due_before.legacy_subagents);
        assert_eq!(due_before.conversations, 2);
        assert!(due_before.all > 0);
        // Remove the corrupt file before extraction so the completion marker writes cleanly
        // (we also verify below that an unreadable file alone never causes a fake `due`).
        std::fs::remove_file(&unreadable_path).unwrap();

        // Begin with an inflated `Due` so `Update::report`'s clamping cannot mask double counting.
        let update = Arc::new(jush_backend_database::update::Update::default());
        update.begin(jush_backend_database::update::Due {
            control: 0,
            conversations: 10,
            all: due_before.all + 10_000,
            legacy_subagents: true,
        });
        update.control_finished();

        // First extraction migrates both legacy parents and all 3 legacy subagents.
        let summary = extract_legacy_subagents(&control, &stores, Some(update.clone()))
            .await
            .unwrap();
        match update.state() {
            jush_web_api_protocol::state::UpdateState::Updating { steps, .. } => {
                let conv_step = steps
                    .iter()
                    .find(|s| s.kind == jush_runner_protocol::release::RestartStepKind::UpdateConversations)
                    .expect("UpdateConversations step present");
                match &conv_step.state {
                    jush_runner_protocol::release::StepState::Running {
                        progress: Some(jush_runner_protocol::release::StepProgress::Conversations {
                            done,
                            total,
                            bytes_done,
                            bytes,
                            ..
                        }),
                        ..
                    } => {
                        assert_eq!(*done, 2, "must count only the 2 legacy parents once each");
                        assert_eq!(*total, 10);
                        assert_eq!(*bytes_done, due_before.all, "exact bytes without double counting");
                        assert_eq!(*bytes, due_before.all + 10_000);
                    }
                    other => panic!("expected conversation progress, got {other:?}"),
                }
            }
            other => panic!("expected Updating state before ready(), got {other:?}"),
        }
        // Once extraction succeeds, `update::due` reports nothing pending.
        assert!(
            jush_backend_database::update::due(&control_path, &conv_dir)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            summary,
            ExtractionSummary {
                parents_scanned: 3,
                parents_migrated: 2,
                subagents_extracted: 3,
            }
        );

        let subs_a = control.subagents_of_root(parent_a.clone()).await.unwrap();
        assert_eq!(subs_a.len(), 2);
        assert_eq!(subs_a[0].subagent.number, 1);
        assert_eq!(subs_a[0].subagent.outcome, Some(SubagentOutcome::Completed));
        assert_eq!(subs_a[1].subagent.number, 2);
        assert_eq!(subs_a[1].subagent.private_parent_id, Some(subs_a[0].subagent.conversation_id.clone()));
        assert_eq!(subs_a[1].subagent.forked_from_number, Some(1));
        assert_eq!(subs_a[1].subagent.outcome, Some(SubagentOutcome::Aborted));

        // Parent B preserves its original #1 without renumbering (links/board stay intact).
        let subs_b = control.subagents_of_root(parent_b.clone()).await.unwrap();
        assert_eq!(subs_b.len(), 1);
        assert_eq!(subs_b[0].subagent.number, 1);
        // Extracted children in a project preserve Selection::Project.
        assert!(matches!(subs_a[0].target, Selection::Project { .. }));
        // Running legacy child #2 receives a persisted completion wake.
        let handoffs = control.assignments().handoffs(user.id.clone()).await.unwrap();
        let report = handoffs.iter().find(|h| h.child == subs_a[1].subagent.conversation_id).unwrap();
        assert!(control.assignments().pending_report(report).await.unwrap().is_some());

        // Child #1 DB contains promoted root node (number = 0), its block, blob, attachment, and command output.
        let child_a1_id = subs_a[0].subagent.conversation_id.clone();
        let child_a1_path = conv_dir.join(format!("{}.sqlite", child_a1_id.as_str().to_ascii_lowercase()));
        assert!(child_a1_path.exists());
        let child_conn = Connection::open(&child_a1_path).unwrap();
        let child_nodes: Vec<(String, i64)> = query(&child_conn, "SELECT id, number FROM nodes", |row| {
            Ok((row.get(0)?, row.get(1)?))
        });
        assert_eq!(child_nodes, vec![(child_a1_id.as_str().to_owned(), 0)]);
        assert_eq!(
            query(&child_conn, "SELECT node_id, idx, blob FROM block_blobs", |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
            }),
            vec![(child_a1_id.as_str().to_owned(), 0, "blob-sha-1".to_owned())]
        );
        assert_eq!(
            query(&child_conn, "SELECT node_id, idx, attachment FROM block_attachments", |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
            }),
            vec![(child_a1_id.as_str().to_owned(), 0, 1)]
        );
        assert_eq!(
            query(&child_conn, "SELECT number, node_id FROM attachments", |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            }),
            vec![(1, Some(child_a1_id.as_str().to_owned()))]
        );
        assert_eq!(
            query(&child_conn, "SELECT command_id FROM command_outputs", |r| r.get::<_, String>(0)),
            vec!["12".to_owned()]
        );
        // Command sequence advances past numeric command_id '12' so new commands never collide.
        let next_cmd: i64 = child_conn
            .query_row("SELECT next FROM sequences WHERE name = 'command'", [], |r| r.get(0))
            .unwrap();
        assert!(next_cmd >= 13, "expected command sequence >= 13, got {next_cmd}");

        // Parent A DB retains root (#0) and side question (NULL), and removed child nodes (#1, #2).
        let parent_a_path = conv_dir.join(format!("{}.sqlite", parent_a.as_str().to_ascii_lowercase()));
        let parent_conn = Connection::open(&parent_a_path).unwrap();
        let remaining: Vec<Option<i64>> = query(&parent_conn, "SELECT number FROM nodes ORDER BY number", |r| r.get(0));
        assert_eq!(remaining, vec![None, Some(0)]);

        // Usage was remapped from (parent_a, agent=1) -> (child_a1_id, agent=0) and rolls up cleanly.
        let child_costs = control.conversation_costs(child_a1_id.clone()).await.unwrap();
        assert_eq!(child_costs.len(), 1);
        assert_eq!(child_costs[0].agent, Some(0));
        let parent_costs = control.conversation_costs(parent_a.clone()).await.unwrap();
        assert!(parent_costs.is_empty());
        let (all_calls, _) = control
            .conversation_calls_with_subagents(parent_a.clone())
            .await
            .unwrap();
        assert_eq!(all_calls.len(), 1);
        assert_eq!(all_calls[0].agent, Some(1));

        // Running extraction again skips scanning via the persisted completion marker.
        let second = extract_legacy_subagents(&control, &stores, None).await.unwrap();
        assert_eq!(second.parents_scanned, 0);
        assert_eq!(second.parents_migrated, 0);
        assert_eq!(second.subagents_extracted, 0);

        let _ = stores.close().await;
        control.close().await.unwrap();
    });
}

#[test]
fn control_migration_isolates_boards_by_workflow_and_adopts_legacy_rows() {
    use jush_shared_types::BoardSchema;

    let shipped = include_str!("../../src/schema/control/from_0_3_6503_dev_subagent_conversations.sql");
    let dir = TempDir::new("pool-board-migration");
    let db_path = dir.0.join("control.sqlite");
    let schema_json = serde_json::to_string(&BoardSchema::default_parallel()).unwrap();
    let conv_wf = ConversationId::try_from("00000000-0000-4000-8000-000000000002").unwrap();
    let conv_default = ConversationId::try_from("00000000-0000-4000-8000-000000000001").unwrap();

    {
        let mut connection = Connection::open(&db_path).unwrap();
        connection.execute_batch(shipped).unwrap();
        connection.pragma_update(None, "user_version", version_of(shipped)).unwrap();
        connection.pragma_update(None, "foreign_keys", false).unwrap();
        connection
            .execute(
                "INSERT INTO conversations
                   (id, user_id, workspace_id, title, title_origin, pinned, sort_order, read_revision, target_kind, context_version, workflow_kind, workflow_id, created_at, updated_at)
                 VALUES
                   (?1, 'u1', 'w1', 'Workflow chat', 'user', 0, 1, 0, 'cloud', 1, 'workflow', 'solo-review', 1, 1),
                   (?2, 'u1', 'w1', 'Default chat', 'user', 0, 2, 0, 'cloud', 1, 'default', NULL, 1, 1)",
                rusqlite::params![conv_wf.as_str(), conv_default.as_str()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO conversation_boards (conversation_id, schema_json, updated_at) VALUES
                   (?1, ?3, 10),
                   (?2, ?3, 20)",
                rusqlite::params![conv_wf.as_str(), conv_default.as_str(), &schema_json],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO conversation_board_rows (conversation_id, row_key, position, cells_json, updated_at) VALUES
                   (?1, 'r1', 1, '{}', 10),
                   (?2, 'r2', 1, '{}', 20)",
                rusqlite::params![conv_wf.as_str(), conv_default.as_str()],
            )
            .unwrap();
        migrate(DatabaseKind::Control, &mut connection).unwrap();

        let migrated_boards = query(
            &connection,
            "SELECT conversation_id, workflow_id FROM conversation_boards ORDER BY conversation_id",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        );
        assert_eq!(
            migrated_boards,
            vec![
                (conv_default.as_str().to_owned(), String::new()),
                (conv_wf.as_str().to_owned(), "solo-review".to_owned()),
            ]
        );
    }

    // Opening ControlService and adopting legacy `''` rows on first board-enabled
    // workflow recovers rows from conversations that were on Default at upgrade.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let control = ControlService::open(&db_path, Arc::new(SystemClock), Arc::new(KeepSeals))
            .await
            .unwrap();
        assert!(
            control
                .adopt_legacy_conversation_board(conv_default.clone(), "solo-review".to_owned())
                .await
                .unwrap()
        );
        let adopted = control
            .board(conv_default, "solo-review".to_owned())
            .await
            .unwrap()
            .expect("legacy board adopted");
        assert_eq!(adopted.rows.len(), 1);
        assert_eq!(adopted.rows[0].key, "r2");
        control.close().await.unwrap();
    });
}

#[test]
fn a_publication_keeps_its_address_and_the_files_of_its_versions() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let dir = TempDir::new("publications");
        let control = ControlService::open(
            &dir.0.join("control.sqlite"),
            Arc::new(SystemClock),
            Arc::new(KeepSeals),
        )
        .await
        .unwrap();
        let user = control
            .create_master(
                "Alex".to_owned(),
                EmailAddress::try_from("alex@example.com".to_owned()).unwrap(),
                PasswordHash::parse("$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA".to_owned()).unwrap(),
            )
            .await
            .unwrap()
            .unwrap()
            .id;
        let at = |ms: i64| Timestamp::from_millisecond(ms).unwrap();
        let key = |text: &str| PublicationKey::try_from(text.to_owned()).unwrap();
        let blob = |digit: &str| BlobRef::try_from(digit.repeat(64)).unwrap();
        let publish = async |digit: &str, fresh: &str, ms: i64| {
            let file = PublishedFile {
                path: "feed.xml".to_owned(),
                blob: blob(digit),
                size: 1,
                media_type: "application/xml".to_owned(),
            };
            let fresh = (PublicationId::try_from(fresh.to_owned()).unwrap(), key(fresh));
            let version = NewVersion { published_at: at(ms), conversation: None, files: vec![file] };
            control.publish(user.clone(), "news".to_owned(), fresh, version).await.unwrap()
        };
        let new = |published: Published| -> PublicationRecord {
            match published {
                Published::New { publication, .. } => publication,
                Published::Unchanged(_) => panic!("there is a new version"),
            }
        };

        let first = new(publish("1", "first", 100).await);
        assert_eq!((first.current.number, first.key.as_str()), (1, "first"));
        assert!(matches!(publish("1", "second", 200).await, Published::Unchanged(same) if same == first));
        // The next versions keep the id and the address of the first.
        let third = { publish("2", "third", 300).await; new(publish("3", "fourth", 400).await) };
        assert_eq!((third.current.number, &third.id, &third.key), (3, &first.id, &first.key));

        let blobs = control.blob_references(user.clone(), at(0)).await.unwrap().blobs;
        assert!(["1", "2", "3"].iter().all(|digit| blobs.contains(&blob(digit))));
        // Version 1 was replaced at 300, and version 2 at 400.
        assert_eq!(control.remove_replaced_versions(user.clone(), at(400)).await.unwrap(), 1);
        let numbers = |versions: Vec<_>| versions.iter().map(|version: &jush_backend_database::publications::PublicationVersion| version.number).collect::<Vec<_>>();
        assert_eq!(numbers(control.publication_versions(user.clone(), first.id.clone()).await.unwrap()), [3, 2]);
        let blobs = control.blob_references(user.clone(), at(0)).await.unwrap().blobs;
        assert!(!blobs.contains(&blob("1")) && blobs.contains(&blob("2")));
        // The version in use stays however old it is.
        assert_eq!(control.remove_replaced_versions(user.clone(), at(i64::from(i32::MAX))).await.unwrap(), 1);
        assert_eq!(control.publication(key("first")).await.unwrap().unwrap().current, third.current);

        assert!(control.reset_publication_key(user.clone(), first.id.clone(), key("reset")).await.unwrap());
        assert_eq!(control.publication(key("first")).await.unwrap(), None);
        assert_eq!(control.publication(key("reset")).await.unwrap().unwrap().id, first.id);

        // A restore makes a version even of the files in use, and none of a
        // version that is gone or of a publication deleted meanwhile, whose
        // name another has by then.
        let restore = async |number: u32| {
            control.restore_version(user.clone(), first.id.clone(), number, at(500), None).await.unwrap()
        };
        let restored = new(restore(3).await.unwrap());
        assert_eq!((restored.current.number, restored.current.restores), (4, Some(3)));
        assert_eq!(restored.current.files, third.current.files);
        assert_eq!(restore(1).await, None);
        assert!(control.remove_publication(user.clone(), first.id.clone()).await.unwrap());
        let other = new(publish("4", "other", 600).await);
        assert_eq!(restore(4).await, None);
        assert_eq!(control.publication(key("other")).await.unwrap().unwrap(), other);
        assert!(control.remove_publication(user.clone(), other.id).await.unwrap());
        assert_eq!(control.publication(key("reset")).await.unwrap(), None);
        assert!(control.blob_references(user, at(0)).await.unwrap().blobs.is_empty());
        control.close().await.unwrap();
    });
}

#[test]
fn has_interrupted_root_turn_distinguishes_root_and_subagent_marks() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let dir = TempDir::new("interrupted-root-turn");
        let control = ControlService::open(
            &dir.0.join("control.sqlite"),
            Arc::new(SystemClock),
            Arc::new(KeepSeals),
        )
        .await
        .unwrap();
        let user = control
            .create_master(
                "Alex".to_owned(),
                EmailAddress::try_from("alex@example.com".to_owned()).unwrap(),
                PasswordHash::parse("$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA".to_owned()).unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        let workspace = control
            .create_workspace(user.id.clone(), "Default".to_owned())
            .await
            .unwrap();
        let root_conv = ConversationId::try_from(Uuid::new_v4().to_string()).unwrap();
        let sub_only_conv = ConversationId::try_from(Uuid::new_v4().to_string()).unwrap();
        for conv in [&root_conv, &sub_only_conv] {
            control
                .create_conversation(
                    user.id.clone(),
                    conv.clone(),
                    ConversationStart::in_workspace(workspace.id.clone()),
                )
                .await
                .unwrap();
        }

        assert!(!control.has_interrupted_root_turn(root_conv.clone()).await.unwrap());
        control.mark_interrupted_turn(root_conv.clone(), true).await.unwrap();
        control.mark_interrupted_turn(sub_only_conv.clone(), false).await.unwrap();

        assert!(control.has_interrupted_root_turn(root_conv.clone()).await.unwrap());
        assert!(!control.has_interrupted_root_turn(sub_only_conv.clone()).await.unwrap());

        assert!(control.take_interrupted_turn(root_conv.clone()).await.unwrap());
        assert!(!control.has_interrupted_root_turn(root_conv).await.unwrap());
        control.close().await.unwrap();
    });
}

#[test]
fn update_due_handles_fresh_install_and_pre_column_control_db() {
    let dir = TempDir::new("update-due-legacy-edge-cases");
    let control_path = dir.0.join("control.sqlite");
    let conv_dir = dir.0.join("conversations");
    std::fs::create_dir_all(&conv_dir).unwrap();

    // Fresh install (missing control DB) reports nothing due.
    assert!(jush_backend_database::update::due(&control_path, &conv_dir).unwrap().is_none());

    // Pre-migration control DB (without `legacy_subagents_extracted` column)
    // alongside one legacy parent DB and one clean DB reports legacy work.
    {
        let conn = Connection::open(&control_path).unwrap();
        let shipped = include_str!("../../src/schema/control/from_0_3_6498.sql");
        conn.execute_batch(shipped).unwrap();
        conn.pragma_update(None, "user_version", version_of(shipped)).unwrap();
    }
    let parent_id = ConversationId::try_from(Uuid::new_v4().to_string()).unwrap();
    let parent_path = conv_dir.join(format!("{}.sqlite", parent_id.as_str().to_ascii_lowercase()));
    {
        let conn = Connection::open(&parent_path).unwrap();
        conn.execute_batch(current(DatabaseKind::Conversation)).unwrap();
        conn.pragma_update(None, "user_version", version_of(current(DatabaseKind::Conversation)))
            .unwrap();
        conn.execute(
            "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, delivered, state, output_revision, leaf, web_search) VALUES
               (?1, 0, NULL, '', 1, 1, 1, 0, '{}', 0, 0, 1),
               ('child-1', 1, ?1, 'worker', 1, 2, 0, 1, '{}', 0, 0, 1)",
            [parent_id.as_str()],
        )
        .unwrap();
    }
    let due = jush_backend_database::update::due(&control_path, &conv_dir)
        .unwrap()
        .expect("pre-column control DB should report due migration");
    assert!(due.legacy_subagents);
    assert!(due.control > 0);
    assert_eq!(due.conversations, 1);
    assert_eq!(due.all, due.control + std::fs::metadata(&parent_path).unwrap().len());
}

#[test]
fn legacy_subagents_preserve_running_children_on_graceful_shutdown() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let dir = TempDir::new("legacy-subagents-graceful-resume");
        let conv_dir = dir.0.join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();
        let control = ControlService::open(
            &dir.0.join("control.sqlite"),
            Arc::new(SystemClock),
            Arc::new(KeepSeals),
        )
        .await
        .unwrap();
        let stores = ConversationStores::open(
            conv_dir.clone(),
            NonZeroUsize::new(4).unwrap(),
            Arc::new(EmptyBlobs),
        )
        .await
        .unwrap();
        let user = control
            .create_master(
                "Alex".to_owned(),
                EmailAddress::try_from("alex@example.com".to_owned()).unwrap(),
                PasswordHash::parse("$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA".to_owned()).unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        let workspace = control
            .create_workspace(user.id.clone(), "Default".to_owned())
            .await
            .unwrap();
        let parent = ConversationId::try_from(Uuid::new_v4().to_string()).unwrap();
        control
            .create_conversation(
                user.id.clone(),
                parent.clone(),
                ConversationStart::in_workspace(workspace.id.clone()),
            )
            .await
            .unwrap();
        // Graceful shutdown marked the parent because its in-tree subagents were running.
        control.mark_interrupted_turn(parent.clone(), false).await.unwrap();

        let device = control
            .create_device(
                user.id.clone(),
                "Laptop".to_owned(),
                RunnerPlatform::Darwin,
                TokenHash::of("test-device-token-graceful"),
                false,
                false,
            )
            .await
            .unwrap();
        // Record a running job belonging to the parent that actually ran under the legacy child.
        control
            .record_running_job("job-child-1".to_owned(), "7".try_into().unwrap(), device.id.clone(), parent.clone(), jush_device_interface::JobDispatch::Sent, None)
            .await
            .unwrap();

        // Real legacy node IDs are 32 lowercase hex digits (simple UUID).
        let running_node = Uuid::new_v4().simple().to_string();
        let done_node = Uuid::new_v4().simple().to_string();
        let model_json = r#"{"providerId":"openai","model":{"id":"gpt-5","name":"GPT-5","contextWindow":128000,"outputLimit":8192,"thinking":[],"acceptedExtensions":null},"thinking":null,"serviceTierId":null}"#;
        let running_state = format!(
            r#"{{"phase":"running","queue":[],"agentInputs":[{{"turnId":"t-in","model":{model_json},"message":{{"id":"msg-1","sender":null,"recipientId":"{running_node}","timestamp":"1970-01-01T00:00:01.010Z","content":"ping","event":{{"type":"message"}}}}}}],"reports":[],"nextTurnReports":[],"watches":[{{"commandId":"7","watch":"unreported"}}],"model":{model_json},"edits":[]}}"#
        );
        let parent_path = conv_dir.join(format!("{}.sqlite", parent.as_str().to_ascii_lowercase()));
        {
            let conn = Connection::open(&parent_path).unwrap();
            conn.execute_batch(current(DatabaseKind::Conversation)).unwrap();
            conn.pragma_update(None, "user_version", version_of(current(DatabaseKind::Conversation)))
                .unwrap();
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, delivered, state, output_revision, leaf, web_search) VALUES
                   (?1, 0, NULL, '', 1, 1000, 1, 0, '{}', 0, 0, 1),
                   (?2, 1, ?1, 'Active worker', 1, 1010, 0, 0, ?3, 1, 0, 1)",
                params![parent.as_str(), running_node, running_state],
            )
            .unwrap();
            let places = format!(r#"{{"{running_node}":{{"stdout":12,"stderr":0}}}}"#);
            conn.execute(
                "INSERT INTO running_commands (command_id, node_id, device_id, job_id, tool_use_id, started_at, places, title, script, service)
                 VALUES ('7', ?1, ?2, 'job-child-1', 'call-1', 1012, ?3, 'cargo test', 'cargo test', 0)",
                params![running_node, device.id.as_str(), places],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, closed_phase, closed_at, delivered, state, output_revision, leaf, web_search)
                 VALUES (?1, 2, ?2, 'Finished worker', 1, 1015, 0, 'completed', 1020, 0, '{}', 1, 0, 1)",
                params![done_node, parent.as_str()],
            )
            .unwrap();
        }

        let summary = extract_legacy_subagents(&control, &stores, None).await.unwrap();
        assert_eq!(summary.subagents_extracted, 2);

        let subs = control.subagents_of_root(parent.clone()).await.unwrap();
        assert_eq!(subs.len(), 2);
        let active = &subs[0].subagent;
        let finished = &subs[1].subagent;
        assert!(active.is_running(), "running legacy child should stay running on graceful shutdown");
        assert!(active.outcome.is_none());
        assert!(
            control
                .has_interrupted_root_turn(active.conversation_id.clone())
                .await
                .unwrap(),
            "running legacy child should be marked in interrupted_turns for auto-resume"
        );
        assert_eq!(finished.outcome, Some(SubagentOutcome::Completed));

        // Verify checkpoint recipientId, running_commands (+ places), command sequence, and running_jobs were remapped.
        let child_path = conv_dir.join(format!("{}.sqlite", active.conversation_id.as_str().to_ascii_lowercase()));
        let child_conn = Connection::open(&child_path).unwrap();
        let copied_state: String = child_conn
            .query_row("SELECT state FROM nodes WHERE number = 0", [], |r| r.get(0))
            .unwrap();
        let state_val: serde_json::Value = serde_json::from_str(&copied_state).unwrap();
        assert_eq!(
            state_val["agentInputs"][0]["message"]["recipientId"].as_str(),
            Some(active.conversation_id.as_str()),
            "pending agent input recipientId must be rewritten from 32-hex legacy id to child conversation id"
        );
        let (rc_node, rc_places): (String, String) = child_conn
            .query_row("SELECT node_id, places FROM running_commands WHERE command_id = '7'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(rc_node, active.conversation_id.as_str());
        let places_val: serde_json::Value = serde_json::from_str(&rc_places).unwrap();
        assert!(places_val.get(active.conversation_id.as_str()).is_some());
        assert!(places_val.get(&running_node).is_none());
        let next_cmd: i64 = child_conn
            .query_row("SELECT next FROM sequences WHERE name = 'command'", [], |r| r.get(0))
            .unwrap();
        assert!(next_cmd >= 8, "command sequence must advance past running_commands id '7'");

        let remapped_jobs = control.running_jobs(device.id.clone()).await.unwrap();
        assert_eq!(remapped_jobs.len(), 1);
        assert_eq!(remapped_jobs[0].conversation, active.conversation_id);

        let handoffs = control.assignments().handoffs(user.id.clone()).await.unwrap();
        assert!(
            !handoffs.iter().any(|h| h.child == active.conversation_id),
            "running child preserved for auto-resume must not get a premature Aborted wake"
        );
        let report = handoffs.iter().find(|h| h.child == finished.conversation_id).unwrap();
        assert!(
            control.assignments().pending_report(report).await.unwrap().is_some(),
            "closed-but-undelivered child should still get its completion wake"
        );

        let _ = stores.close().await;
        control.close().await.unwrap();
    });
}

#[test]
fn summary_facts_expose_pending_watches_and_ended_turn_details() {
    use jush_backend_database::tree::Terminal;
    use jush_shared_types::{Block, ErrorBlock, Model, ModelSelection, ResponseBlock, Timestamp};

    let dir = TempDir::new("summary-facts-subagent-settle");
    let path = dir.0.join("conv.sqlite");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(current(DatabaseKind::Conversation)).unwrap();
    conn.pragma_update(None, "user_version", version_of(current(DatabaseKind::Conversation)))
        .unwrap();

    let root = Uuid::new_v4().to_string();
    let model = ModelSelection {
        provider_id: "openai".to_owned(),
        model: Model {
            id: "gpt-5".to_owned(),
            name: "GPT-5".to_owned(),
            context_window: 128_000,
            output_limit: Some(8_192),
            thinking: Vec::new(),
            accepted_extensions: None,
        },
        thinking: None,
        service_tier_id: None,
    };
    let model_json = serde_json::to_string(&model).unwrap();
    let idle_clean = format!(
        r#"{{"phase":"idle","queue":[],"agentInputs":[],"reports":[],"nextTurnReports":[],"watches":[{{"commandId":"1","watch":"service"}}],"model":{model_json},"edits":[]}}"#
    );
    let idle_watching_cmd = format!(
        r#"{{"phase":"idle","queue":[],"agentInputs":[],"reports":[],"nextTurnReports":[],"watches":[{{"commandId":"2","watch":"unreported"}}],"model":{model_json},"edits":[]}}"#
    );
    conn.execute(
        "INSERT INTO nodes (id, number, parent_id, description, round, started_at, can_spawn, delivered, state, output_revision, leaf, web_search)
         VALUES (?1, 0, NULL, '', 1, 1000, 1, 0, ?2, 1, 1, 1)",
        params![root, idle_clean],
    )
    .unwrap();
    let response = Block::Response(ResponseBlock {
        id: jush_shared_types::BlockId::try_from("resp-1").unwrap(),
        created_at: Timestamp::from_millisecond(2_000).unwrap(),
        request: None,
        model: model.clone(),
        sent_at: None,
        first_sent_at: None,
        first_output_at: None,
        usage: None,
    });
    let resp_body = zstd::bulk::compress(&serde_json::to_vec(&response).unwrap(), 0).unwrap();
    conn.execute(
        "INSERT INTO blocks (record, node_id, idx, format, type, id, forkable, outside_turn, resumed, body)
         VALUES (1, ?1, 0, 21, 'response', 'resp-1', 1, 0, 0, ?2)",
        params![root, resp_body],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO path_runs (node_id, start, first, length, source) VALUES (?1, 0, 0, 1, NULL)",
        params![root],
    )
    .unwrap();

    // Service-only watch counts as no pending work, and Response records created_at.
    let facts = jush_backend_database::tree::summary(&conn).unwrap();
    assert!(!facts.has_pending_work);
    let last = facts.last_turn.expect("response turn recorded");
    assert_eq!(last.outcome, Terminal::Response);
    assert_eq!(last.created_at, Timestamp::from_millisecond(2_000).unwrap());
    assert!(last.error_code.is_none());

    // A non-service watch marks `has_pending_work = true` so the subagent is not misreported Completed.
    conn.execute("UPDATE nodes SET state = ?1 WHERE id = ?2", params![idle_watching_cmd, root])
        .unwrap();
    let watching_facts = jush_backend_database::tree::summary(&conn).unwrap();
    assert!(watching_facts.has_pending_work);

    // An Error terminal block exposes both error code and error message.
    conn.execute("UPDATE nodes SET state = ?1 WHERE id = ?2", params![idle_clean, root])
        .unwrap();
    let error_block = Block::Error(ErrorBlock {
        id: jush_shared_types::BlockId::try_from("err-1").unwrap(),
        created_at: Timestamp::from_millisecond(3_000).unwrap(),
        request: None,
        model,
        message: "You've hit your usage limit".to_owned(),
        code: Some("usage_limit".to_owned()),
        diagnostics: None,
        outside_turn: false,
        device: None,
        account: None,
    });
    let err_body = zstd::bulk::compress(&serde_json::to_vec(&error_block).unwrap(), 0).unwrap();
    conn.execute(
        "INSERT INTO blocks (record, node_id, idx, format, type, id, forkable, outside_turn, resumed, body)
         VALUES (2, ?1, 1, 21, 'error', 'err-1', 1, 0, 0, ?2)",
        params![root, err_body],
    )
    .unwrap();
    conn.execute("UPDATE path_runs SET length = 2 WHERE node_id = ?1", params![root])
        .unwrap();
    let err_facts = jush_backend_database::tree::summary(&conn).unwrap();
    assert!(!err_facts.has_pending_work);
    let err_turn = err_facts.last_turn.expect("error turn recorded");
    assert_eq!(err_turn.outcome, Terminal::Error);
    assert_eq!(err_turn.created_at, Timestamp::from_millisecond(3_000).unwrap());
    assert_eq!(err_turn.error_code.as_deref(), Some("usage_limit"));
    assert_eq!(err_turn.error_message.as_deref(), Some("You've hit your usage limit"));
}

#[test]
fn search_indexes_agent_messages_for_history_but_keeps_product_search_scoped() {
    use jush_backend_database::search::{
        HistoryQuery, IndexedAgent, IndexedConversation, IndexedMessage, SearchIndexes, SearchKind,
        TranscriptChange, searchable_text,
    };
    use jush_backend_database::tree::SavedVersion;
    use jush_shared_types::{
        AgentMessage, AgentMessageBlock, AgentMessageEvent, Block, BlockId, CompletionOutcome,
        Model, ModelSelection, NodeId, Sender, TextBlock, Timestamp, TurnId,
    };
    use jush_web_api_protocol::ids::UserId;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let dir = TempDir::new("search-agent-message");
        let indexes = SearchIndexes::open(dir.0.clone()).await.unwrap();
        let user = UserId::try_from("u1").unwrap();
        let conv = ConversationId::try_from(Uuid::new_v4().to_string()).unwrap();
        let model = ModelSelection {
            provider_id: "openai".to_owned(),
            model: Model {
                id: "gpt-5".to_owned(),
                name: "GPT-5".to_owned(),
                context_window: 128_000,
                output_limit: Some(8_192),
                thinking: Vec::new(),
                accepted_extensions: None,
            },
            thinking: None,
            service_tier_id: None,
        };

        let peer_sender = Sender {
            id: NodeId::try_from(Uuid::new_v4().to_string()).unwrap(),
            number: 2,
            description: "Shader worker".to_owned(),
            round: 1,
            conversation: None,
        };
        let agent_msg = Block::AgentMessage(AgentMessageBlock {
            id: BlockId::try_from("blk-am-1").unwrap(),
            created_at: Timestamp::from_millisecond(1_000).unwrap(),
            request: None,
            turn_id: TurnId::try_from("turn-1").unwrap(),
            model: model.clone(),
            message: AgentMessage {
                id: BlockId::try_from("blk-am-1").unwrap(),
                sender: Some(peer_sender.clone()),
                recipient_id: NodeId::try_from(conv.as_str().to_owned()).unwrap(),
                timestamp: Timestamp::from_millisecond(1_000).unwrap(),
                content: "Shader cache warmup finished".to_owned(),
                event: AgentMessageEvent::Message {},
                origin: None,
            },
            run: None,
            entries: Vec::new(),
        });
        let blank_msg = Block::AgentMessage(AgentMessageBlock {
            id: BlockId::try_from("blk-am-blank").unwrap(),
            created_at: Timestamp::from_millisecond(1_500).unwrap(),
            request: None,
            turn_id: TurnId::try_from("turn-1").unwrap(),
            model: model.clone(),
            message: AgentMessage {
                id: BlockId::try_from("blk-am-blank").unwrap(),
                sender: Some(peer_sender.clone()),
                recipient_id: NodeId::try_from(conv.as_str().to_owned()).unwrap(),
                timestamp: Timestamp::from_millisecond(1_500).unwrap(),
                content: "   ".to_owned(),
                event: AgentMessageEvent::Message {},
                origin: None,
            },
            run: None,
            entries: Vec::new(),
        });
        let completion_msg = Block::AgentMessage(AgentMessageBlock {
            id: BlockId::try_from("blk-am-done").unwrap(),
            created_at: Timestamp::from_millisecond(2_500).unwrap(),
            request: None,
            turn_id: TurnId::try_from("turn-2").unwrap(),
            model: model.clone(),
            message: AgentMessage {
                id: BlockId::try_from("blk-am-done").unwrap(),
                sender: Some(peer_sender),
                recipient_id: NodeId::try_from(conv.as_str().to_owned()).unwrap(),
                timestamp: Timestamp::from_millisecond(2_500).unwrap(),
                content: "Pipeline benchmark passed".to_owned(),
                event: AgentMessageEvent::Completion {
                    outcome: CompletionOutcome::Completed,
                },
                origin: None,
            },
            run: None,
            entries: Vec::new(),
        });
        let answer = Block::Text(TextBlock {
            id: BlockId::try_from("blk-ans-1").unwrap(),
            created_at: Timestamp::from_millisecond(2_000).unwrap(),
            request: None,
            model,
            text: "Acknowledged shader status".to_owned(),
            ended_at: None,
            forkable: true,
            code_files: None,
            pictures: None,
            entries: Vec::new(),
        });

        let indexed_am = searchable_text(&agent_msg).expect("non-empty agent message is searchable");
        assert_eq!(indexed_am.kind, SearchKind::AgentMessage);
        assert!(searchable_text(&blank_msg).is_none(), "blank agent message is not indexed");
        let indexed_ans = searchable_text(&answer).expect("answer is searchable");

        indexes
            .index(
                &user,
                &conv,
                IndexedConversation {
                    title: "Graphics Pipeline".to_owned(),
                    agents: vec![IndexedAgent {
                        agent: 0,
                        version: SavedVersion { revision: 1, blocks: 2 },
                        messages: vec![
                            IndexedMessage {
                                block: agent_msg.id().clone(),
                                position: 0,
                                text: indexed_am,
                            },
                            IndexedMessage {
                                block: answer.id().clone(),
                                position: 1,
                                text: indexed_ans,
                            },
                        ],
                    }],
                },
            )
            .await
            .unwrap();

        // History search finds AgentMessage with empty kinds and with --from user kinds.
        let all_hits = indexes
            .find_in(
                &user,
                &conv,
                0,
                HistoryQuery {
                    words: vec!["warmup".to_owned()],
                    any: false,
                    kinds: Vec::new(),
                    after: None,
                    before: None,
                    oldest: false,
                    limit: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(all_hits.len(), 1);
        assert_eq!(all_hits[0].kind, SearchKind::AgentMessage);

        // Incremental `apply` indexes newly written Completion reports too.
        let applied = indexes
            .apply(
                &user,
                &conv,
                TranscriptChange::new(
                    0,
                    SavedVersion { revision: 1, blocks: 2 },
                    SavedVersion { revision: 2, blocks: 3 },
                    &[(2, completion_msg)],
                ),
            )
            .await
            .unwrap();
        assert!(applied);
        let completion_hits = indexes
            .find_in(
                &user,
                &conv,
                0,
                HistoryQuery {
                    words: vec!["benchmark".to_owned()],
                    any: false,
                    kinds: Vec::new(),
                    after: None,
                    before: None,
                    oldest: false,
                    limit: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(completion_hits.len(), 1);
        assert_eq!(completion_hits[0].kind, SearchKind::AgentMessage);

        // User-only (`--from user`) stays scoped to `SearchKind::Message`, excluding reports.
        let user_only = indexes
            .find_in(
                &user,
                &conv,
                0,
                HistoryQuery {
                    words: vec!["shader".to_owned()],
                    any: false,
                    kinds: vec![SearchKind::Message],
                    after: None,
                    before: None,
                    oldest: false,
                    limit: None,
                },
            )
            .await
            .unwrap();
        assert!(user_only.is_empty());

        let agent_side = indexes
            .find_in(
                &user,
                &conv,
                0,
                HistoryQuery {
                    words: vec!["warmup".to_owned()],
                    any: false,
                    kinds: vec![SearchKind::Answer, SearchKind::Command],
                    after: None,
                    before: None,
                    oldest: false,
                    limit: None,
                },
            )
            .await
            .unwrap();
        assert!(agent_side.is_empty());

        // Product search stays scoped to title, Message, and Answer.
        let product_hits = indexes
            .find(&user, vec!["warmup".to_owned()], vec![conv.clone()], 10)
            .await
            .unwrap();
        assert!(product_hits.is_empty());
    });
}

