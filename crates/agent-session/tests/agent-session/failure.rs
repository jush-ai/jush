//! What a root's failed turn does with the input that arrives after it.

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
/// into the failed turn and starts nothing. Once the failure has passed, the
/// message held before still starts nothing by itself, while the next one
/// opens a turn that reads both. A later failure holds again.
// One session and four scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_message_after_a_failure_that_passed_opens_a_turn() {
    let provider = ScriptedRuntime::new([used_up(), answer("read both"), used_up(), answer("unexpected")]);
    let store = MemoryTreeStore::new();
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;
    session.send(text("build it"), turn("t1")).unwrap().await.unwrap_err();
    let failure = session.failed_turn().expect("the turn failed").id;

    session.accept_agent_message(agent_message("one")).await.unwrap();
    session.settled().await;
    let blocks = session.transcript().blocks;
    assert_eq!(kinds(&blocks[blocks.len() - 2..]), ["error", "agent_message"]);
    assert_eq!(provider.requests().len(), 1, "the failed turn holds the message");

    session.failure_passed(&BlockId::try_from("another-failure").unwrap());
    session.accept_agent_message(agent_message("two")).await.unwrap();
    session.settled().await;
    assert_eq!(provider.requests().len(), 1, "another failure passing ends no hold");

    session.failure_passed(&failure);
    session.settled().await;
    assert_eq!(provider.requests().len(), 1, "what the hold wrote starts nothing by itself");

    session.accept_agent_message(agent_message("three")).await.unwrap();
    until(|| provider.requests().len() == 2).await;
    session.settled().await;
    let requests = provider.requests();
    for read in ["Result one", "Result two", "Result three"] {
        assert!(asks(&requests[1], read), "{read} in {:?}", requests[1].items);
    }
    assert!(session.failed_turn().is_none());

    session.accept_agent_message(agent_message("four")).await.unwrap();
    until(|| provider.requests().len() == 3).await;
    session.settled().await;
    assert!(session.failed_turn().is_some());
    session.accept_agent_message(agent_message("five")).await.unwrap();
    session.settled().await;
    assert_eq!(provider.requests().len(), 3, "the new failure holds again");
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
            schedule: None,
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
