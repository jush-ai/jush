//! What a root's failed turn does with the input that arrives after it.

use jush_agent_session::Notice;
use super::*;

fn answer(text: &str) -> Turn {
    Turn::Events(vec![event::text(text), event::response(0, 0)])
}

fn used_up() -> Turn {
    Turn::Events(vec![event::error(
        "You've hit your usage limit",
        Some(ErrorCode::UsageLimit),
    )])
}

/// Whether the request `request` shows the model the text `read`.
fn asks(request: &jush_provider_common::InferenceRequest, read: &str) -> bool {
    // The items' debug form escapes the text as a string literal does.
    let escaped = format!("{read:?}");
    format!("{:?}", request.items).contains(&escaped[1..escaped.len() - 1])
}

/// A root's failed turn holds a message from another agent: it is written
/// into the failed turn and starts nothing. Once the failure has passed and
/// what the turn took stays, the message held before starts nothing by itself,
/// while the next one opens a turn that reads both. A later failure holds
/// again, and goes on with what it took once it has passed: the model reads
/// that last, and nothing Jush adds.
// One session and four scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_message_after_a_failure_that_passed_opens_a_turn() {
    let provider = ScriptedRuntime::new([used_up(), answer("read both"), used_up(), used_up()]);
    let store = MemoryTreeStore::new();
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;
    session.send(text("build it"), turn("t1")).unwrap().await.unwrap_err();
    let failure = session.failed_turn().expect("the turn failed").id;

    let first = session.accept_agent_message(Notice::Message, agent_message("one")).await.unwrap();
    assert_eq!(first, jush_agent_session::AgentMessageDelivery::HeldByFailure);
    session.settled().await;
    let blocks = session.transcript().blocks;
    assert_eq!(kinds(&blocks[blocks.len() - 2..]), ["error", "agent_message"]);
    assert_eq!(provider.requests().len(), 1, "the failed turn holds the message");

    session.failure_passed(&BlockId::try_from("another-failure").unwrap(), TakenInput::GoesOn);
    let second = session.accept_agent_message(Notice::Message, agent_message("two")).await.unwrap();
    assert_eq!(second, jush_agent_session::AgentMessageDelivery::HeldByFailure);
    session.settled().await;
    assert_eq!(provider.requests().len(), 1, "another failure passing ends no hold");

    session.failure_passed(&failure, TakenInput::Stays);
    session.settled().await;
    assert_eq!(provider.requests().len(), 1, "what the hold wrote starts nothing by itself");

    let third = session.accept_agent_message(Notice::Message, agent_message("three")).await.unwrap();
    assert_eq!(third, jush_agent_session::AgentMessageDelivery::Woke);
    until(|| provider.requests().len() == 2).await;
    session.settled().await;
    let requests = provider.requests();
    for read in ["Result one", "Result two", "Result three"] {
        assert!(asks(&requests[1], read), "{read} in {:?}", requests[1].items);
    }
    assert!(session.failed_turn().is_none());

    session.accept_agent_message(Notice::Message, agent_message("four")).await.unwrap();
    until(|| provider.requests().len() == 3).await;
    session.settled().await;
    assert!(session.failed_turn().is_some());
    session.accept_agent_message(Notice::Message, agent_message("five")).await.unwrap();
    session.settled().await;
    assert_eq!(provider.requests().len(), 3, "the new failure holds again");

    let failure = session.failed_turn().expect("the turn failed").id;
    session.failure_passed(&failure, TakenInput::GoesOn);
    until(|| provider.requests().len() == 4).await;
    session.settled().await;
    let request = &provider.requests()[3];
    assert!(asks(request, "Result five"), "{:?}", request.items);
    assert!(!asks(request, "Continue from where you left off."), "{:?}", request.items);

    let failure = session.failed_turn().expect("the turn failed again").id;
    session.failure_passed(&failure, TakenInput::GoesOn);
    session.settled().await;
    assert_eq!(provider.requests().len(), 4, "a failure that took nothing starts nothing");
}

/// Restoring an interrupted turn with waiting input in its checkpoint keeps
/// the session idle on `wake()`, so restart-resume can still resume with its
/// restart reason and the waiting input in context.
#[tokio::test(flavor = "local")]
async fn restored_interrupted_turn_holds_waiting_input_for_restart_resume() {
    let provider = ScriptedRuntime::new([
        Turn::pending(),
        answer("resumed with waiting input"),
    ]);
    let store = MemoryTreeStore::new();
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;
    let _handle = session.send(text("work"), turn("t1")).unwrap();
    until(|| provider.requests().len() == 1).await;
    // Arrives while the turn runs and stays in the checkpoint on shutdown.
    let admitted = session.accept_agent_message(Notice::Message, agent_message("waiting")).await.unwrap();
    assert_eq!(admitted, jush_agent_session::AgentMessageDelivery::Woke);
    session.dispose().await.unwrap();

    let checkpoint = store.checkpoint(&root()).expect("checkpoint saved");
    let (restored, _) = restore_session(
        checkpoint,
        &store,
        &provider,
        test_runtime(Vec::new()),
        Arc::new(FixedClock(Timestamp::UNIX_EPOCH)),
    )
    .await;
    restored.wake();
    restored.settled().await;

    assert_eq!(restored.phase(), jush_shared_types::SessionPhase::Idle);
    assert_eq!(provider.requests().len(), 1, "restore wake must not race ahead of restart resume");
    let failure = restored
        .failed_turn()
        .expect("interrupted turn exposes its failure for Resume");
    assert_eq!(failure.code.as_deref(), Some(jush_agent_transcript::INTERRUPTED_CODE));

    let reason = "Jush resumed this turn after the backend restarted.";
    restored.resume(Some(reason)).unwrap().await.unwrap();
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(asks(&requests[1], reason), "restart reason missing from {:?}", requests[1].items);
    assert!(asks(&requests[1], "Result waiting"), "waiting message missing from {:?}", requests[1].items);
}

// Two sessions and three scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_users_turn_that_a_schedule_joined_stays_theirs_when_it_resumes_after_a_restart() {
    let (held, release) = gated_turn(vec![event::tool_call("c1", "work", json!({})), event::response(0, 0)]);
    let provider = ScriptedRuntime::new([held, Turn::pending(), answer("done")]);
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output("ok")) }));
    let session = start(&provider, vec![work], &store, SessionConfig::default()).await;
    let _handle = session.send(text("work"), turn("t1")).unwrap();
    until(|| provider.requests().len() == 1).await;
    session.steer_message(scheduled_message("run1")).unwrap();
    let _ = release.send(());
    until(|| provider.requests().len() == 2).await;
    session.dispose().await.unwrap();

    let checkpoint = store.checkpoint(&root()).expect("checkpoint saved");
    let clock = Arc::new(FixedClock(Timestamp::UNIX_EPOCH));
    let (restored, _) = restore_session(checkpoint, &store, &provider, test_runtime(Vec::new()), clock).await;
    restored.resume(Some("Jush resumed this turn.")).unwrap().await.unwrap();

    assert_asked_answer(&restored, &store, "done");
}

/// An interrupted turn holds command reports and agent messages on restore
/// (so crashes and `resumeAfterRestart = false` never auto-start), and wakes
/// on the next agent message once the shard marks the interruption passed.
#[tokio::test(flavor = "local")]
async fn interrupted_turn_holds_reports_until_passed_and_then_wakes_on_message() {
    let provider = ScriptedRuntime::new([
        Turn::Events(service_call("17", false, "build")),
        Turn::pending(),
        answer("woke after failure_passed"),
    ]);
    let store = MemoryTreeStore::new();
    let runtime = test_runtime(Vec::new());
    let commands = runtime.commands.clone();
    let session = start_at(
        &provider,
        TestRuntime {
            tools: vec![service_tool(&commands)],
            ..runtime
        },
        &store,
        SessionConfig::default(),
        Arc::new(FixedClock(Timestamp::UNIX_EPOCH)),
    )
    .await;
    let _handle = session.send(text("start build"), turn("t1")).unwrap();
    until(|| provider.requests().len() == 2).await;
    session.dispose().await.unwrap();

    let checkpoint = store.checkpoint(&root()).expect("checkpoint saved");
    let restored_runtime = test_runtime(Vec::new());
    let restored_commands = restored_runtime.commands.clone();
    restored_commands.start("17", "build");
    let (restored, _) = restore_session(
        checkpoint,
        &store,
        &provider,
        TestRuntime {
            tools: vec![service_tool(&restored_commands)],
            ..restored_runtime
        },
        Arc::new(FixedClock(Timestamp::UNIX_EPOCH)),
    )
    .await;
    restored.wake();
    restored.settled().await;
    assert!(restored.failed_before_restore());
    // A command ending after an unresumed interruption must not start a turn.
    restored_commands.end("17");
    tokio::task::yield_now().await;
    restored.settled().await;
    assert_eq!(provider.requests().len(), 2, "report on interrupted turn stays held");

    let failure = restored.failed_turn().expect("interrupted failure remains").id;
    let held = restored.accept_agent_message(Notice::Message, agent_message("before-pass")).await.unwrap();
    assert_eq!(held, jush_agent_session::AgentMessageDelivery::HeldByFailure);
    restored.settled().await;
    assert_eq!(provider.requests().len(), 2);

    assert!(!restored.failed_before_restore(), "the turn took input since");
    restored.failure_passed(&failure, TakenInput::Stays);
    restored.settled().await;
    assert_eq!(provider.requests().len(), 2, "passing the hold starts nothing by itself");

    let woke = restored.accept_agent_message(Notice::Message, agent_message("after-pass")).await.unwrap();
    assert_eq!(woke, jush_agent_session::AgentMessageDelivery::Woke);
    until(|| provider.requests().len() == 3).await;
    restored.settled().await;
    assert!(restored.failed_turn().is_none());
}

/// Re-admitting an already-delivered duplicate message reports whether *that*
/// message is held in the failed turn, not merely whether a later turn failed.
#[tokio::test(flavor = "local")]
async fn duplicate_agent_message_delivery_tracks_each_message() {
    let provider = ScriptedRuntime::new([answer("answered earlier"), used_up()]);
    let store = MemoryTreeStore::new();
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;

    let earlier = agent_message("earlier");
    assert_eq!(
        session.accept_agent_message(Notice::Message, earlier.clone()).await.unwrap(),
        jush_agent_session::AgentMessageDelivery::Woke
    );
    until(|| provider.requests().len() == 1).await;
    session.settled().await;

    session.send(text("now fail"), turn("t2")).unwrap().await.unwrap_err();
    let failure = session.failed_turn().expect("second turn failed").id;

    // Duplicate of the earlier answered message is not held by the later failure.
    assert_eq!(
        session.accept_agent_message(Notice::Message, earlier).await.unwrap(),
        jush_agent_session::AgentMessageDelivery::Woke
    );

    // A message written into the failed turn remains held even if re-sent after `failure_passed`.
    let held = agent_message("held");
    assert_eq!(
        session.accept_agent_message(Notice::Message, held.clone()).await.unwrap(),
        jush_agent_session::AgentMessageDelivery::HeldByFailure
    );
    session.settled().await;
    session.failure_passed(&failure, TakenInput::Stays);
    assert_eq!(
        session.accept_agent_message(Notice::Message, held).await.unwrap(),
        jush_agent_session::AgentMessageDelivery::HeldByFailure
    );
    assert_eq!(provider.requests().len(), 2);
}

/// An agent message sent during a compaction over a failed turn reports
/// `HeldByFailure` and does not start a turn when the compaction finishes.
#[tokio::test(flavor = "local")]
async fn agent_message_during_compaction_over_failed_turn_is_held() {
    let (compact_turn, release_compact) = gated_turn(vec![
        event::text("Summary of earlier work."),
        event::response(0, 0),
    ]);
    let provider = ScriptedRuntime::new([
        answer("first"),
        used_up(),
        compact_turn,
    ]);
    let store = MemoryTreeStore::new();
    let session = start(
        &provider,
        Vec::new(),
        &store,
        SessionConfig {
            compaction: CompactionConfig { automatic: false },
            ..SessionConfig::default()
        },
    )
    .await;
    let mut small = model_of("stub", "small-model");
    small.model.context_window = 1_000;
    session
        .update_model(ModelSwitch {
            model: Box::new(small),
            runtime: None,
        })
        .unwrap();

    session.send(text(&"x".repeat(3_000)), turn("t1")).unwrap().await.unwrap();
    session.send(text("again"), turn("t2")).unwrap().await.unwrap_err();

    let compacting = session.compact().unwrap();
    until(|| provider.requests().len() == 3).await;

    let delivery = session
        .accept_agent_message(Notice::Message, agent_message("during-compact"))
        .await
        .unwrap();
    assert_eq!(delivery, jush_agent_session::AgentMessageDelivery::HeldByFailure);

    let _ = release_compact.send(());
    compacting.await.unwrap();
    session.settled().await;
    assert_eq!(provider.requests().len(), 3, "compaction end must not start a turn for a held message");
}

/// A session whose failed requests are retried at once for up to
/// `max_failing`; none with no time to fail.
fn fast_retry_config(max_failing: std::time::Duration) -> SessionConfig {
    SessionConfig {
        retry: jush_agent_session::RetryPolicy {
            max_failing,
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::from_secs(1),
        },
        ..SessionConfig::default()
    }
}

fn overloaded_error() -> ProviderEvent {
    event::error(
        "An error occurred while processing your request.",
        Some(ErrorCode::Overloaded),
    )
}

// One session and three scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn mid_stream_overloaded_after_drafted_tool_call_unwinds_and_retries_cleanly() {
    let provider = ScriptedRuntime::new([
        // Attempt 1 drafts a tool call then fails mid-stream before Response.
        Turn::Events(vec![
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingDelta("planning".into()),
            event::tool_call("c1", "work", json!({"step": 1})),
            overloaded_error(),
        ]),
        // Attempt 2 succeeds with a fresh tool call.
        Turn::Events(vec![
            event::tool_call("c2", "work", json!({"step": 2})),
            event::response(10, 5),
        ]),
        // Final answer after tool execution.
        answer("all done"),
    ]);
    let store = MemoryTreeStore::new();
    let seen_calls = Rc::new(RefCell::new(Vec::<String>::new()));
    let work = tool("work", {
        let seen_calls = seen_calls.clone();
        move |inv| {
            let seen_calls = seen_calls.clone();
            Box::pin(async move {
                seen_calls.borrow_mut().push(inv.tool_use_id);
                Ok(output("ok"))
            })
        }
    });
    let retries = Rc::new(Cell::new(0_u32));
    let session = start(&provider, vec![work], &store, fast_retry_config(std::time::Duration::from_secs(60))).await;
    let _sub = session.subscribe({
        let retries = retries.clone();
        move |event| {
            if let SessionEvent::RetryScheduled { .. } = event {
                retries.set(retries.get() + 1);
            }
        }
    });

    session.send(text("run it"), turn("t1")).unwrap().await.unwrap();

    assert_eq!(provider.remaining(), 0);
    assert_eq!(retries.get(), 1);
    assert_eq!(*seen_calls.borrow(), vec!["c2".to_owned()]);
    let blocks = session.history().await.unwrap().blocks;
    assert!(
        !blocks
            .iter()
            .any(|b| matches!(b, Block::ToolCall(call) if call.tool_use_id == "c1")),
        "unexecuted drafted call c1 must be unwound on retry"
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, Block::ToolCall(call) if call.tool_use_id == "c2" && call.status == jush_shared_types::ToolCallStatus::Completed)),
        "retried call c2 must execute and complete"
    );
}

// One session and two scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn terminal_stream_failure_after_drafted_tool_call_strips_unexecuted_call_and_resumes_cleanly()
{
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingDelta("planning".into()),
            event::tool_call("c1", "work", json!({})),
            overloaded_error(),
        ]),
        answer("recovered cleanly"),
    ]);
    let store = MemoryTreeStore::new();
    let runs = Rc::new(Cell::new(0_u32));
    let work = tool("work", {
        let runs = runs.clone();
        move |_| {
            runs.set(runs.get() + 1);
            Box::pin(async { Ok(output("ok")) })
        }
    });
    let session = start(&provider, vec![work], &store, fast_retry_config(std::time::Duration::ZERO)).await;

    let err = session.send(text("do work"), turn("t1")).unwrap().await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("overloaded"));
    assert_eq!(runs.get(), 0);

    let failed_blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&failed_blocks),
        ["user", "thinking", "error"],
        "unexecuted drafted tool call must be stripped before recording failure"
    );

    // Resuming unwinds [thinking, error] cleanly without stacking aborted tool calls.
    session.resume(None).unwrap().await.unwrap();
    assert_eq!(provider.remaining(), 0);
    let resumed_blocks = session.history().await.unwrap().blocks;
    assert!(
        !resumed_blocks.iter().any(|b| matches!(b, Block::ToolCall(_))),
        "no aborted tool calls should remain after resume"
    );
    assert_eq!(kinds(&resumed_blocks), ["user", "text", "response"]);
}

// One session and one scripted request: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn terminal_stream_failure_after_visible_text_keeps_text_and_strips_unexecuted_call() {
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            event::text("Checking status now."),
            event::tool_call("c1", "work", json!({})),
            overloaded_error(),
        ]),
        answer("must not retry after visible text"),
    ]);
    let store = MemoryTreeStore::new();
    let runs = Rc::new(Cell::new(0_u32));
    let work = tool("work", {
        let runs = runs.clone();
        move |_| {
            runs.set(runs.get() + 1);
            Box::pin(async { Ok(output("ok")) })
        }
    });
    let session = start(&provider, vec![work], &store, fast_retry_config(std::time::Duration::from_secs(60))).await;

    let err = session.send(text("check"), turn("t1")).unwrap().await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("overloaded"));
    assert_eq!(runs.get(), 0);
    assert_eq!(
        provider.requests().len(),
        1,
        "visible text before error must not auto-retry"
    );

    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        ["user", "text", "error"],
        "visible text must remain while the unexecuted drafted tool call is stripped"
    );
}

// Pure in-memory crash-recovery invariant check: sub-millisecond.
#[test]
fn cut_resume_point_still_preserves_executing_tool_call_on_disk() {
    let model = model_of("stub", "model");
    let blocks = vec![
        Block::User(jush_shared_types::UserBlock {
            id: BlockId::try_from("u-1").unwrap(),
            turn_id: turn("t1"),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: model.clone(),
            content: vec![jush_shared_types::UserContentBlock::Text {
                text: "run command".into(),
            }],
            preamble: None,
            sent_by: None,
            assignment_id: None,
            labels: Labels::new(),
            comments: Vec::new(),
            entries: Vec::new(),
        }),
        Block::ToolCall(jush_shared_types::ToolCallBlock {
            id: BlockId::try_from("tc-1").unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model,
            tool_use_id: "c1".into(),
            tool_name: "shell".into(),
            input: "{}".into(),
            status: jush_shared_types::ToolCallStatus::Executing,
            output: Vec::new(),
            view: None,
            writing_started_at: None,
            ended_at: None,
            run: None,
            entries: Vec::new(),
        }),
    ];
    let point = jush_agent_transcript::resume_point_within(&blocks).unwrap();
    assert_eq!(
        point.cut, 2,
        "crash recovery on disk must never unwind an executing ToolCall"
    );
}

// Reproduces Lower #1: stripping the first drafted ToolCall in `[ToolCall,
// Thinking, Error]` must recalculate the retained Thinking block's `run` so it
// does not reference the removed ToolCall's block ID.
#[tokio::test(flavor = "local")]
async fn stripping_first_drafted_tool_call_recomputes_run_of_retained_steps() {
    let provider = ScriptedRuntime::new([Turn::Events(vec![
        event::tool_call("c1", "work", json!({})),
        ProviderEvent::ThinkingStart,
        ProviderEvent::ThinkingDelta("after call".into()),
        overloaded_error(),
    ])]);
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output("ok")) }));
    let session = start(&provider, vec![work], &store, fast_retry_config(std::time::Duration::ZERO)).await;

    let err = session.send(text("go"), turn("t1")).unwrap().await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("overloaded"));

    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(kinds(&blocks), ["user", "thinking", "error"]);
    let Block::Thinking(thinking) = &blocks[1] else {
        panic!("expected thinking block");
    };
    assert_eq!(
        thinking.run.as_ref(),
        Some(&thinking.id),
        "retained thinking block's run must point to itself, not the stripped tool call"
    );
}

// Reproduces Finding 7: if the rewrite save inside strip_unexecuted_calls
// fails, the original provider failure must still be recorded and returned.
#[tokio::test(flavor = "local")]
async fn failed_cleanup_save_preserves_original_provider_failure() {
    struct FailRewriteStore {
        inner: Rc<dyn jush_agent_store::SessionStore>,
    }

    impl jush_agent_store::SessionStore for FailRewriteStore {
        fn save(
            &self,
            update: jush_agent_store::CheckpointUpdate,
        ) -> futures_util::future::LocalBoxFuture<'_, Result<(), jush_agent_store::StoreError>>
        {
            if update.moved_from.is_some() {
                return Box::pin(async {
                    Err(jush_agent_store::StoreError::Failed("disk full".into()))
                });
            }
            self.inner.save(update)
        }

        fn load(
            &self,
        ) -> futures_util::future::LocalBoxFuture<
            '_,
            Result<Option<jush_agent_store::Checkpoint>, jush_agent_store::StoreError>,
        > {
            self.inner.load()
        }

        fn blocks(
            &self,
            range: std::ops::Range<usize>,
        ) -> futures_util::future::LocalBoxFuture<
            '_,
            Result<jush_agent_store::Rows, jush_agent_store::StoreError>,
        > {
            self.inner.blocks(range)
        }

        fn received_input<'a>(
            &'a self,
            id: &'a BlockId,
        ) -> futures_util::future::LocalBoxFuture<
            'a,
            Result<Option<jush_shared_types::Block>, jush_agent_store::StoreError>,
        > {
            self.inner.received_input(id)
        }

        fn position<'a>(
            &'a self,
            id: &'a BlockId,
        ) -> futures_util::future::LocalBoxFuture<
            'a,
            Result<Option<usize>, jush_agent_store::StoreError>,
        > {
            self.inner.position(id)
        }

        fn last_of(
            &self,
            kind: jush_agent_store::Kind,
            end: usize,
        ) -> futures_util::future::LocalBoxFuture<
            '_,
            Result<Option<usize>, jush_agent_store::StoreError>,
        > {
            self.inner.last_of(kind, end)
        }

        fn blocks_of(
            &self,
            kinds: Vec<jush_agent_store::Kind>,
            range: std::ops::Range<usize>,
        ) -> futures_util::future::LocalBoxFuture<
            '_,
            Result<Vec<(usize, Block)>, jush_agent_store::StoreError>,
        > {
            self.inner.blocks_of(kinds, range)
        }

        fn turn_position<'a>(
            &'a self,
            turn: &'a TurnId,
        ) -> futures_util::future::LocalBoxFuture<
            'a,
            Result<Option<usize>, jush_agent_store::StoreError>,
        > {
            self.inner.turn_position(turn)
        }

        fn earlier(
            &self,
            end: usize,
        ) -> futures_util::future::LocalBoxFuture<
            '_,
            Result<jush_agent_store::EarlierRows, jush_agent_store::StoreError>,
        > {
            self.inner.earlier(end)
        }

        fn prefix(
            &self,
            length: usize,
        ) -> futures_util::future::LocalBoxFuture<
            '_,
            Result<Option<jush_agent_store::StoredPrefix>, jush_agent_store::StoreError>,
        > {
            self.inner.prefix(length)
        }

        fn switch(
            &self,
            position: usize,
            version: u32,
            held_from: usize,
        ) -> futures_util::future::LocalBoxFuture<
            '_,
            Result<jush_agent_store::Switched, jush_agent_store::StoreError>,
        > {
            self.inner.switch(position, version, held_from)
        }

        fn blobs(&self) -> &dyn jush_agent_store::media::BlobStore {
            self.inner.blobs()
        }
    }

    let provider = ScriptedRuntime::new([Turn::Events(vec![
        event::tool_call("c1", "work", json!({})),
        overloaded_error(),
    ])]);
    let tree = MemoryTreeStore::new();
    let root_id = root();
    let failing_store: Rc<dyn jush_agent_store::SessionStore> = Rc::new(FailRewriteStore {
        inner: tree.session_store(&root_id),
    });
    let work = tool("work", |_| Box::pin(async { Ok(output("ok")) }));
    let session = AgentSession::create(
        jush_agent_session::SessionInit {
            id: root_id.clone(),
            model: test_model(),
            runtime: Box::new(provider.clone()),
        },
        jush_agent_session::SessionDeps {
            runtime: Rc::new(test_runtime(vec![work])),
            store: failing_store,
            ids: Rc::new(SequentialIds::new("id")),
            clock: Arc::new(FixedClock(Timestamp::UNIX_EPOCH)),
            config: fast_retry_config(std::time::Duration::ZERO),
        },
    );
    tree.create_node(
        NodeRecord::root(root_id, Timestamp::UNIX_EPOCH),
        session.first_checkpoint(),
    )
    .await
    .unwrap();

    let err = session.send(text("go"), turn("t1")).unwrap().await.unwrap_err();
    assert_eq!(
        err.code.as_deref(),
        Some("overloaded"),
        "original provider error must not be replaced by save_failed"
    );
    let blocks = session.history().await.unwrap().blocks;
    assert!(
        blocks.iter().any(|b| matches!(
            b,
            Block::Error(error) if error.code.as_deref() == Some("overloaded")
        )),
        "transcript must record the original overloaded error"
    );
}
