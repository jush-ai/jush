//! Compaction: passes before a turn, inside a turn and before a model switch,
//! the session copy that writes the summary, the `compact` action, and the
//! request prefix a provider caches.
//!
//! A compacted history is what every later request of the conversation rests
//! on: a pass that leaves an invalid request breaks the conversation for good.
//! So compaction is verified at three levels beyond these scenarios:
//!
//! - the invariants over generated sessions (`generated.rs`);
//! - a real model, by hand, over the large recorded conversation
//!   (`crates/agent-server/fixtures/compaction`), run against DeepSeek before a
//!   release that changes compaction;
//! - the product, a conversation on the development backend with a small
//!   context limit, a command left running and a subagent working through
//!   several passes.

use jush_agent_session::{
    Notice, TranscriptSnapshot, compaction_refusal, testing::COMPACTION_SUMMARY_INSTRUCTION,
};
use jush_agent_store::{
    media::{BlobStore, ModelView},
    testing::{MemoryBlobs, png},
};
use jush_agent_transcript::{
    COMPACTION_NOTE, RequestView, compaction_window,
    estimate::{block_tokens, context_tokens, encrypted_reasoning_tokens},
    replay,
    testing::RESUME_TEXT,
};
use jush_provider_common::{
    AudioLimits, PromptCache, ProviderFailure, RequestLimits, RequestPurpose, testing::TokioClock,
};
use jush_shared_types::{
    BlockId, EditCopies, EditKind, EditSegment, EditedFile, Entry, Labels, MediaSource, ModelWire,
    PathChange, QueuedMessage, ThinkingCapability, ThinkingConfig, TokenUsage,
};

use super::*;

/// A model whose window makes 800 tokens the threshold.
fn small_model() -> ModelSelection {
    let mut model = model_of("stub", "small-model");
    model.model.context_window = 1_000;
    model
}

/// A session whose model has a 1,000-token window.
async fn small_session(
    provider: &ScriptedRuntime,
    tools: Vec<(String, Invoke)>,
    store: &Rc<MemoryTreeStore>,
) -> AgentSession {
    small_session_with(provider, tools, store, CompactionConfig::default()).await
}

/// A session whose model has a 1,000-token window and which compacts as
/// `compaction` says.
async fn small_session_with(
    provider: &ScriptedRuntime,
    tools: Vec<(String, Invoke)>,
    store: &Rc<MemoryTreeStore>,
    compaction: CompactionConfig,
) -> AgentSession {
    let config = SessionConfig {
        compaction,
        ..SessionConfig::default()
    };
    let session = start(provider, tools, store, config).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();
    session
}

/// Compaction that runs only when asked, so the history written with it can
/// grow over any threshold.
fn only_when_asked() -> CompactionConfig {
    CompactionConfig { automatic: false }
}

/// The node `root` restored from a copy of `store`, compacting at 80% of its
/// model's window: a history written without compaction meets a threshold it
/// is over.
async fn restore_compacting(store: &MemoryTreeStore, provider: &ScriptedRuntime) -> AgentSession {
    let copy = store.copy();
    let checkpoint = copy.checkpoint(&root()).unwrap();
    let config = SessionConfig {
        compaction: CompactionConfig::default(),
        ..SessionConfig::default()
    };
    let (session, _) = restore_configured(
        checkpoint,
        &copy,
        provider,
        test_runtime(Vec::new()),
        Arc::new(FixedClock(Timestamp::UNIX_EPOCH)),
        config,
    ).await;
    session
}

/// An answer whose usage anchors nothing, so the estimate is the blocks'.
fn answer(text: &str) -> Turn {
    Turn::Events(vec![event::text(text), event::response(0, 0)])
}

/// A summary request that exceeds the model's context.
fn too_long() -> Turn {
    Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "prompt is too long".into(),
        code: Some(ErrorCode::ContextLengthExceeded),
        diagnostics: None,
        retry_after: None,
    })])
}

/// A 750-token message.
fn long_message() -> Vec<jush_shared_types::UserContentBlock> {
    text(&"x".repeat(3_000))
}

/// Whether `request` is a summary request: its last user message ends with
/// the summary instruction, which no request of the session carries.
fn is_copy(request: &jush_provider_common::InferenceRequest) -> bool {
    request.items.iter().any(|item| match item {
        InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
            content.last() == Some(&UserPart::Text(COMPACTION_SUMMARY_INSTRUCTION.to_owned()))
        }
        _ => false,
    })
}

/// How many items each summary request held, in order.
fn summary_sizes(provider: &ScriptedRuntime) -> Vec<usize> {
    provider
        .requests()
        .iter()
        .filter(|request| is_copy(request))
        .map(|request| request.items.len())
        .collect()
}

fn user_item(message: &str) -> InferenceItem {
    InferenceItem::UserMessage {
        content: sent_text(message),
    }
}

/// The user's `message` with the summary instruction as one more text
/// block, as a summary request ends a history that ends with the message.
fn instructed_item(message: &str) -> InferenceItem {
    let mut content = sent_text(message);
    content.push(UserPart::Text(COMPACTION_SUMMARY_INSTRUCTION.to_owned()));
    InferenceItem::UserMessage { content }
}

/// The summary of a `compaction_boundary` as the model receives it.
fn summary_item(summary: &str) -> InferenceItem {
    user_item(&format!("<summary>\n{summary}\n</summary>"))
}

/// What the model receives of a `compaction_boundary` that kept the user's
/// messages `kept`, oldest first, each by its index and its text, and holds
/// `summary`: the note, each message after its index, then the summary.
fn boundary_items(kept: &[(u64, &str)], summary: &str) -> Vec<InferenceItem> {
    let mut items = vec![user_item(COMPACTION_NOTE)];
    items.extend(kept.iter().map(|(index, text)| user_item(&format!("[#{index}]\n{text}"))));
    items.push(summary_item(summary));
    items
}

/// `text`, kept as the message at `index`, cut to the 100 tokens of the
/// user's words a 1,000-token window keeps, its index included.
fn within_words(index: u64, text: &str) -> &str {
    &text[..400 - format!("[#{index}]\n").len()]
}

fn answer_item(model_id: &str, answer: &str) -> InferenceItem {
    InferenceItem::AssistantText {
        model_id: model_id.into(),
        text: answer.into(),
    }
}

#[tokio::test(flavor = "local")]
async fn a_history_over_the_threshold_is_compacted_before_the_turn_by_a_copy_that_repeats_its_prefix()
 {
    let provider = ScriptedRuntime::new([
        answer("first answer"),
        answer("  summary of the first turn\n"),
        answer("second answer"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    let changes = Rc::new(RefCell::new(Vec::new()));
    let _listener = session.subscribe({
        let changes = changes.clone();
        move |event| match event {
            SessionEvent::PhaseChanged { phase } => changes.borrow_mut().push(format!("{phase:?}")),
            SessionEvent::WaitingChanged { waited_ms } => changes
                .borrow_mut()
                .push(if waited_ms.is_some() { "waits" } else { "waits no more" }.to_owned()),
            _ => {}
        }
    });
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    changes.borrow_mut().clear();
    session
        .send(text(&"y".repeat(400)), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    let requests = provider.requests();
    let [first, summary, second] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    // The copy's request is the request the second message would have
    // made, the first as the session sent it, its answer and the message,
    // with the instruction as one more text block of that message; same
    // system prompt, tools and model.
    assert!(is_copy(summary) && !is_copy(second));
    // It carries the session's id, which keeps it with the session's
    // requests at the vendor.
    assert_eq!(summary.session_id, first.session_id);
    let mut expected = first.items.to_vec();
    expected.extend([
        answer_item("small-model", "first answer"),
        instructed_item(&"y".repeat(400)),
    ]);
    assert_eq!(summary.items.as_ref(), expected.as_slice());
    assert_eq!(summary.system_prompt, second.system_prompt);
    assert_eq!(summary.model_id, "small-model");
    // The boundary stands where that request's content ends; the answer to
    // it and the next message are kept, and the marker ends them.
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "user",
            "compaction_marker",
            "text",
            "response"
        ]
    );
    let Block::CompactionBoundary(boundary) = &blocks[1] else {
        unreachable!();
    };
    assert_eq!(boundary.summary, "summary of the first turn");
    let Block::CompactionMarker(marker) = &blocks[5] else {
        unreachable!();
    };
    assert_eq!(marker.boundary_id, boundary.id);
    let summarized = ModelView::of(0, &blocks[..1], &HeldMedia::default()).unwrap();
    let model = small_model().model;
    let request = RequestView::new(&summarized, &model, RequestLimits::default(), &[]);
    assert_eq!(marker.compacted_tokens, block_tokens(&blocks[0], &request));
    // The boundary keeps the user's message beside its summary.
    assert_eq!(
        second.items.as_ref(),
        [
            // The message, cut to the 100 tokens of the user's words a
            // 1,000-token window keeps.
            boundary_items(&[(0, within_words(0, &"x".repeat(400)))], "summary of the first turn"),
            vec![
                answer_item("small-model", "first answer"),
                user_item(&"y".repeat(400)),
            ],
        ]
        .concat()
    );
    // The turn waits for the model from its start; the page shows the pass
    // instead of the wait, which starts again at the pass's end.
    assert_eq!(
        *changes.borrow(),
        ["Running", "waits", "Compacting", "waits no more", "Running", "waits", "waits no more", "Idle"]
    );
    // The copy saved nothing and its runtime was closed.
    assert!(store.saves().iter().all(|(node, _)| node == &root()));
    assert_eq!(provider.closes(), 1);
}

// One session and four scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_limit_on_the_models_window_lowers_the_token_threshold_from_the_next_check() {
    let provider = ScriptedRuntime::new([
        answer("first answer"),
        answer("second answer"),
        answer("summary of the first turns"),
        answer("third answer"),
    ]);
    let store = MemoryTreeStore::new();
    let runtime = test_runtime(Vec::new());
    let window = runtime.window_in_use.clone();
    let session = start_on(&provider, runtime, &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();
    session
        .send(text(&"x".repeat(1_600)), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    // About 430 tokens: under 500, the threshold of the model's own window,
    // half of it.
    session.send(text("second"), turn("t2")).unwrap().await.unwrap();

    // The user limits the model's window to 600 tokens; the next turn's
    // check compacts at 300.
    window.set(Some(600));
    session.send(text("third"), turn("t3")).unwrap().await.unwrap();

    let copies: Vec<bool> = provider.requests().iter().map(is_copy).collect();
    assert_eq!(copies, [false, false, true, false]);
    let kinds = kinds(&session.history().await.unwrap().blocks);
    assert!(
        kinds.iter().any(|kind| kind == "compaction_boundary"),
        "{kinds:?}"
    );
}

#[tokio::test(flavor = "local")]
async fn a_request_repeats_the_one_before_as_its_prefix_a_pass_restarts_it_at_its_summary_and_a_restored_session_asks_the_same()
 {
    let provider = ScriptedRuntime::new([
        answer("answer A"),
        answer("answer B"),
        answer("summary of A"),
        answer("answer C"),
        answer("answer D"),
        answer("answer D again"),
    ]);
    let store = MemoryTreeStore::new();
    let (note, _) = counted("note", "noted");
    let session =
        small_session_with(&provider, vec![note.clone()], &store, only_when_asked()).await;
    let question_b = "b".repeat(480);
    session.send(text("A"), turn("A")).unwrap().await.unwrap();
    session
        .send(text(&question_b), turn("B"))
        .unwrap()
        .await
        .unwrap();
    session.compact().unwrap().await.unwrap();
    session.send(text("C"), turn("C")).unwrap().await.unwrap();
    let before_d = store.copy();
    session.send(text("D"), turn("D")).unwrap().await.unwrap();
    // The same history in another session: other block ids, another clock.
    let (restored, _) = restore_session(
        before_d.checkpoint(&root()).unwrap(),
        &before_d,
        &provider,
        test_runtime(vec![note]),
        Arc::new(FixedClock("2026-09-26T12:00:00Z".parse().unwrap())),
    ).await;
    restored.send(text("D"), turn("D")).unwrap().await.unwrap();

    let requests = provider.requests();
    let [a, b, summary, c, d, d_again] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    // The summary request is the whole history, b and its answer, with the
    // instruction after it as a message of its own, since the history ends
    // with an answer.
    assert_eq!(
        summary.items.as_ref(),
        [
            b.items.to_vec(),
            vec![
                answer_item("small-model", "answer B"),
                user_item(COMPACTION_SUMMARY_INSTRUCTION)
            ]
        ]
        .concat()
    );
    // Each request repeats the one before and its answer, with the same
    // system prompt and tools.
    assert_eq!(
        b.items.as_ref(),
        [
            a.items.to_vec(),
            vec![
                answer_item("small-model", "answer A"),
                user_item(&question_b)
            ]
        ]
        .concat()
    );
    for request in [b, c, d] {
        assert_eq!(request.system_prompt, a.system_prompt);
        assert_eq!(request.tools, a.tools);
    }
    // A pass starts the prefix again at its boundary, which stands at the end
    // of a, the latest answered request that leaves the recent work after it:
    // the 166 estimated tokens after its end, the question B among them, reach
    // the 150 a 1,000-token window keeps, and the 23 after b do not.
    //
    // The boundary keeps the message A, with what came after a's end as it was
    // written, and the next request repeats that.
    assert_eq!(
        c.items.as_ref(),
        [
            boundary_items(&[(0, "A")], "summary of A"),
            vec![
                answer_item("small-model", "answer A"),
                user_item(&question_b),
                answer_item("small-model", "answer B"),
                user_item("C"),
            ],
        ]
        .concat()
    );
    assert_eq!(
        d.items.as_ref(),
        [
            c.items.to_vec(),
            vec![answer_item("small-model", "answer C"), user_item("D")]
        ]
        .concat()
    );
    // Each request says how many of its items the latest answered request
    // carried: none before the first answer, and none after a pass until the
    // first answer after it.
    assert_eq!(
        [a, b, c, d].map(|request| request.prompt_cache),
        [0, a.items.len(), 0, c.items.len()]
            .map(|answered_items| PromptCache::Session {
                answered_items,
                shared_context_items: 0,
            })
    );
    // What a request holds comes from the history alone.
    assert_eq!(
        (
            d_again.items.as_ref(),
            &d_again.system_prompt,
            &d_again.tools,
            &d_again.model_id
        ),
        (d.items.as_ref(), &d.system_prompt, &d.tools, &d.model_id)
    );
}

#[tokio::test(flavor = "local")]
async fn a_summary_request_that_exceeds_the_context_is_retried_with_the_window_then_half_of_it() {
    let provider = ScriptedRuntime::new([
        answer("one"),
        answer("two"),
        too_long(),
        too_long(),
        answer("summary of the first half"),
        answer("done"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session
        .send(text(&"a".repeat(600)), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    session
        .send(text(&"b".repeat(600)), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    session
        .send(text(&"c".repeat(800)), turn("t3"))
        .unwrap()
        .await
        .unwrap();

    // The three summary requests held:
    //
    // - The first, the whole history, five items, the instruction joined to the
    //   third message.
    // - The second, the window alone, what the second request carried, three
    //   items, the instruction joined to its second message.
    // - The third, the first half of that window, two blocks, and the
    //   instruction after the answer.
    assert_eq!(summary_sizes(&provider), [5, 3, 3]);
    let blocks = session.history().await.unwrap().blocks;
    let boundaries = blocks
        .iter()
        .filter(|block| matches!(block, Block::CompactionBoundary(_)))
        .count();
    assert_eq!(boundaries, 1);
    assert!(
        matches!(&blocks[2], Block::CompactionBoundary(_)),
        "{:?}",
        kinds(&blocks)
    );
}

#[tokio::test(flavor = "local")]
async fn a_blank_summary_compacts_nothing_and_a_failed_one_fails_the_turn_with_its_failure_record() {
    let provider = ScriptedRuntime::new([
        answer("first"),
        answer("   "),
        answer("second"),
        Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
            message: "the key expired".into(),
            code: Some(ErrorCode::AuthExpired),
            diagnostics: None,
            retry_after: None,
        })]),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    session
        .send(text(&"y".repeat(400)), turn("t2"))
        .unwrap()
        .await
        .unwrap();
    let failed = session
        .send(text(&"z".repeat(400)), turn("t3"))
        .unwrap()
        .await;

    assert_eq!(failed.unwrap_err().code.as_deref(), Some("auth_expired"));
    let blocks = session.history().await.unwrap().blocks;
    assert!(
        !blocks.iter().any(|block| matches!(
            block,
            Block::CompactionBoundary(_) | Block::CompactionMarker(_)
        )),
        "{:?}",
        kinds(&blocks)
    );
    // The failed summary request is the turn's failure record, as a failed
    // request of the turn's own would be, and the turn it ended is
    // unfinished.
    assert_eq!(
        kinds(&blocks),
        [
            "user", "text", "response", "user", "text", "response", "user", "error"
        ]
    );
    let Some(Block::Error(error)) = blocks.last() else {
        unreachable!("the kinds end with an error");
    };
    assert!(!error.outside_turn);
}

/// A request refused for an expired key, which is never retried.
fn expired_key() -> Turn {
    Turn::Events(vec![event::error(
        "the key expired",
        Some(ErrorCode::AuthExpired),
    )])
}

// One session and two scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_failed_compact_after_a_finished_answer_leaves_a_failure_record_that_ended_no_turn() {
    let provider = ScriptedRuntime::new([answer("first"), expired_key()]);
    let store = MemoryTreeStore::new();
    let session = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    let failed = session.compact().unwrap().await;

    assert_eq!(failed.unwrap_err().code.as_deref(), Some("auth_expired"));
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(kinds(&blocks), ["user", "text", "response", "error"]);
    let Some(Block::Error(error)) = blocks.last() else {
        unreachable!("the kinds end with an error");
    };
    assert!(error.outside_turn, "{error:?}");
}

// One session and two scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_compact_stopped_after_a_finished_answer_leaves_no_stop_to_continue() {
    let provider = ScriptedRuntime::new([answer("first"), Turn::pending()]);
    let store = MemoryTreeStore::new();
    let session = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    let compacting = session.compact().unwrap();
    until(|| provider.requests().len() == 2).await;

    let stopped = session.abort().await;

    assert_eq!(stopped.target, Some(AbortTarget::ActiveCompaction));
    assert_eq!(compacting.await, Ok(ActionEnd::Aborted));
    // The answer had finished: no `abort` block offers Continue on it.
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        ["user", "text", "response"]
    );
}

// One session and five scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_compact_stopped_after_a_finished_turn_holds_neither_a_later_message_nor_a_report() {
    let provider = ScriptedRuntime::new([
        Turn::Events(service_call("17", true, "Build")),
        answer("building"),
        Turn::pending(),
        answer("read the news"),
        answer("checked the build"),
    ]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig {
        compaction: only_when_asked(),
        ..SessionConfig::default()
    };
    let runtime = test_runtime(Vec::new());
    let commands = runtime.commands.clone();
    let runtime = TestRuntime {
        tools: vec![service_tool(&commands)],
        ..runtime
    };
    let session = start_at(
        &provider,
        runtime,
        &store,
        config,
        Arc::new(TokioClock::new(Timestamp::UNIX_EPOCH)),
    )
    .await;
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    let compacting = session.compact().unwrap();
    until(|| provider.requests().len() == 3).await;
    session.abort().await;
    assert_eq!(compacting.await, Ok(ActionEnd::Aborted));
    // The stop wrote nothing: no marker.
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        ["user", "tool_call:completed", "response", "text", "response"]
    );

    // A message that comes after the stop wakes the session as usual.
    session
        .accept_agent_message(Notice::Message, agent_message("news"))
        .await
        .unwrap();
    session.settled().await;
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks[5..]),
        ["agent_message", "text", "response"]
    );
    // So does the report of the command the turn left running, once it
    // ends.
    commands.end("17");
    until(|| provider.requests().len() == 5).await;
    session.settled().await;
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks[8..]),
        ["wakeup", "text", "response"]
    );
}

// One session and four scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_failed_turn_compacted_afterwards_is_resumed_after_the_summary_and_keeps_the_divider() {
    let provider = ScriptedRuntime::new([
        answer("first"),
        expired_key(),
        answer("summary"),
        answer("second"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    session
        .send(text("again"), turn("t2"))
        .unwrap()
        .await
        .unwrap_err();
    session.compact().unwrap().await.unwrap();
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "user",
            "error",
            "compaction_marker"
        ]
    );

    session.resume(None).unwrap().await.unwrap();

    // The failure left nothing but its record, so the turn reruns from its
    // message, after the summary; the compaction stays where it was.
    let requests = provider.requests();
    assert_eq!(
        requests[3].items.as_ref(),
        [
            boundary_items(&[(0, within_words(0, &"x".repeat(400)))], "summary"),
            vec![
                answer_item("small-model", "first"),
                user_item("again"),
            ],
        ]
        .concat()
    );
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "user",
            "compaction_marker",
            "text",
            "response"
        ]
    );
}

// One session and one scripted request: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn the_usage_and_the_compact_gate_count_against_the_limit_the_user_set() {
    let provider = ScriptedRuntime::new([Turn::Events(vec![
        event::text("first"),
        event::response(400, 0),
    ])]);
    let store = MemoryTreeStore::new();
    let runtime = test_runtime(Vec::new());
    let window = runtime.window_in_use.clone();
    let session = start_on(&provider, runtime, &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();
    session.send(text("first"), turn("t1")).unwrap().await.unwrap();

    let full = session.context_usage().await.unwrap();
    assert_eq!(
        (full.tokens, full.window, full.compact_from),
        (400, Some(1_000), Some(500))
    );
    // The page words the refusal from its code and values.
    let refusal = compaction_refusal(&full, false).expect("40% is below the threshold");
    assert_eq!(
        (refusal.code.as_str(), &refusal.params),
        (
            "compaction_unavailable",
            &[
                ("thresholdPercent".to_owned(), serde_json::json!(50)),
                ("usedPercent".to_owned(), serde_json::json!(40)),
            ]
            .into(),
        )
    );

    // The user limits the model's window to 600 tokens.
    window.set(Some(600));
    let limited = session.context_usage().await.unwrap();
    assert_eq!(
        (limited.tokens, limited.window, limited.compact_from),
        (400, Some(600), Some(300))
    );
    assert_eq!(compaction_refusal(&limited, false), None);
    assert_eq!(session.held_context_usage().await, Some(limited));
}

/// A message with `image`, which the store's namespace holds.
fn image_message(image: &BlobRef) -> Vec<UserContentBlock> {
    vec![
        UserContentBlock::Text {
            text: "What is on the screen?".into(),
        },
        UserContentBlock::Image {
            source: MediaSource::Ref {
                r#ref: image.clone(),
                media_type: "image/png".into(),
                width: None,
                height: None,
            },
        },
    ]
}

/// The node `root` restored from a copy of `store`, which holds no media's
/// bytes yet.
async fn restored(store: &MemoryTreeStore, provider: &ScriptedRuntime) -> AgentSession {
    let copy = store.copy();
    let checkpoint = copy.checkpoint(&root()).unwrap();
    let (session, _) = restore_session(
        checkpoint,
        &copy,
        provider,
        test_runtime(Vec::new()),
        Arc::new(FixedClock(Timestamp::UNIX_EPOCH)),
    ).await;
    session
}

// Two restores and one blob read from memory: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_restored_session_tells_its_usage_without_a_blob_while_its_media_lie_before_the_anchor() {
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![event::text("A login form."), event::response(5_000, 10)]),
        expired_key(),
    ]);
    let blobs = MemoryBlobs::new();
    let store = MemoryTreeStore::with_blobs(blobs.clone());
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "model-a", &[FileExtension::Png])),
            runtime: None,
        })
        .unwrap();
    let image = blobs.put(png(4, 3, 1)).await.unwrap();
    session
        .send(image_message(&image), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    // The image went out in the request the latest response measured: the
    // estimate is that usage, and needs no byte of it.
    assert_eq!(
        restored(&store, &provider).await
            .held_context_usage()
            .await
            .map(|usage| usage.tokens),
        Some(5_010)
    );

    // The next message's image was never answered, so it weighs, and only
    // its bytes can say how much.
    let failed = session.send(image_message(&image), turn("t2")).unwrap().await;
    assert!(failed.is_err());
    let after_failure = restored(&store, &provider).await;
    assert_eq!(after_failure.held_context_usage().await, None);
    let read = after_failure.context_usage().await.unwrap();
    assert!(read.tokens >= 5_010 + 1_600, "{read:?}");
}

#[tokio::test(flavor = "local")]
async fn stop_during_a_summary_closes_the_copy_and_ends_the_action_as_stopped() {
    let provider = ScriptedRuntime::new([answer("first"), Turn::pending()]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    let running = session.send(text(&"y".repeat(400)), turn("t2")).unwrap();
    until(|| provider.requests().len() == 2).await;
    assert_eq!(session.phase(), SessionPhase::Compacting);

    let stopped = session.abort().await;

    assert_eq!(stopped.target, Some(AbortTarget::ActiveCompaction));
    assert_eq!(running.await, Ok(ActionEnd::Aborted));
    // Nothing of the answer showed: the message goes back to the composer.
    assert_eq!(stopped.given_back.map(|message| message.id), Some(turn("t2")));
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        ["user", "text", "response"]
    );
    // The turn's own request never went out.
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(provider.closes(), 1);
}

/// A summary answer that calls `note`, with `text` beside the call when
/// there is some.
fn calling_answer(id: &str, text: Option<&str>) -> Turn {
    let mut events: Vec<ProviderEvent> = text.map(event::text).into_iter().collect();
    events.push(event::tool_call(id, "note", json!({})));
    events.push(event::response(0, 0));
    Turn::Events(events)
}

// Three sessions and eleven scripted requests, the retry's wait on a paused
// clock: a few milliseconds.
#[tokio::test(flavor = "local", start_paused = true)]
async fn a_tool_the_model_calls_during_a_summary_never_runs() {
    // Beside text, the call is left: the text is the summary.
    let provider = ScriptedRuntime::new([
        answer("first"),
        calling_answer("beside", Some("summary beside a call")),
        answer("second"),
    ]);
    let store = MemoryTreeStore::new();
    let (note, runs) = counted("note", "noted");
    let session = small_session(&provider, vec![note.clone()], &store).await;
    session.send(long_message(), turn("t1")).unwrap().await.unwrap();
    session.send(text(&"y".repeat(400)), turn("t2")).unwrap().await.unwrap();
    assert_eq!(runs.get(), 0);
    let blocks = session.history().await.unwrap().blocks;
    assert!(!blocks.iter().any(|block| matches!(block, Block::ToolCall(_))));
    let Block::CompactionBoundary(boundary) = &blocks[1] else {
        panic!("{:?}", kinds(&blocks));
    };
    assert_eq!(boundary.summary, "summary beside a call");

    // A call alone is a failed summary request: it is asked again, and the
    // client hears of the retry.
    let provider = ScriptedRuntime::new([
        answer("first"),
        calling_answer("alone", None),
        answer("summary asked again"),
        answer("second"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, vec![note.clone()], &store).await;
    let retries = Rc::new(Cell::new(0));
    let _listener = session.subscribe({
        let retries = retries.clone();
        move |event| {
            if let SessionEvent::RetryScheduled { .. } = event {
                retries.set(retries.get() + 1);
            }
        }
    });
    session.send(long_message(), turn("t1")).unwrap().await.unwrap();
    session.send(text(&"y".repeat(400)), turn("t2")).unwrap().await.unwrap();
    assert_eq!(runs.get(), 0);
    assert_eq!(retries.get(), 1);
    let requests = provider.requests();
    assert_eq!(requests[2].items, requests[1].items);
    let blocks = session.history().await.unwrap().blocks;
    let Block::CompactionBoundary(boundary) = &blocks[1] else {
        panic!("{:?}", kinds(&blocks));
    };
    assert_eq!(boundary.summary, "summary asked again");

    // A second answer of a call alone fails the pass, and with it the turn.
    let provider = ScriptedRuntime::new([
        answer("first"),
        calling_answer("alone", None),
        calling_answer("again", None),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, vec![note], &store).await;
    session.send(long_message(), turn("t1")).unwrap().await.unwrap();
    let failed = session.send(text(&"y".repeat(400)), turn("t2")).unwrap().await;
    assert!(failed.is_err());
    assert_eq!(runs.get(), 0);
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        ["user", "text", "response", "user", "error"]
    );
}

#[tokio::test(flavor = "local")]
async fn a_turn_whose_usage_keeps_reaching_the_threshold_compacts_at_most_three_times() {
    // Every response reports 900 tokens, over the threshold of 500: each
    // round of tools is followed by a pass, until the third. The user's
    // messages are short, so each pass frees what the answers held.
    let round = |call: &str| {
        Turn::Events(vec![
            event::tool_call(call, "work", json!({})),
            event::response(900, 0),
        ])
    };
    let provider = ScriptedRuntime::new([
        answer(&"f".repeat(1_600)),
        round("c1"),
        answer("summary one"),
        round("c2"),
        answer("summary two"),
        round("c3"),
        answer("summary three"),
        round("c4"),
        Turn::Events(vec![event::text("done"), event::response(900, 0)]),
    ]);
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output(&"w".repeat(800))) }));
    let session = small_session(&provider, vec![work], &store).await;
    session.send(text("start"), turn("t1")).unwrap().await.unwrap();

    session
        .send(text("go on"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    let blocks = session.history().await.unwrap().blocks;
    let count = |kind: &str| kinds(&blocks).iter().filter(|each| *each == kind).count();
    assert_eq!(count("compaction_boundary"), 3);
    assert_eq!(count("resume"), 3);
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test(flavor = "local")]
async fn a_long_turn_that_drops_below_the_threshold_after_each_pass_compacts_more_than_three_times()
{
    // A productive long turn reaches the 500-token threshold four times, with
    // each pass bringing the next response back below the threshold (200).
    // Because the cap counts consecutive over-threshold passes, all four
    // compactions run in one turn.
    let round = |call: &str, tokens: u64| {
        Turn::Events(vec![
            event::tool_call(call, "work", json!({})),
            event::response(tokens, 0),
        ])
    };
    let provider = ScriptedRuntime::new([
        answer(&"f".repeat(1_600)),
        round("c1", 900),
        answer("summary one"),
        round("c2", 200),
        round("c3", 900),
        answer("summary two"),
        round("c4", 200),
        round("c5", 900),
        answer("summary three"),
        round("c6", 200),
        round("c7", 900),
        answer("summary four"),
        Turn::Events(vec![event::text("done"), event::response(200, 0)]),
    ]);
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output(&"w".repeat(800))) }));
    let session = small_session(&provider, vec![work], &store).await;
    session.send(text("start"), turn("t1")).unwrap().await.unwrap();

    session
        .send(text("go on"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    let blocks = session.history().await.unwrap().blocks;
    let count = |kind: &str| kinds(&blocks).iter().filter(|each| *each == kind).count();
    assert_eq!(count("compaction_boundary"), 4);
    assert_eq!(count("resume"), 4);
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test(flavor = "local")]
async fn responses_without_usage_do_not_reset_the_consecutive_compaction_cap() {
    let round = |call: &str, tokens: u64| {
        Turn::Events(vec![
            event::tool_call(call, "work", json!({})),
            event::response(tokens, 0),
        ])
    };
    let no_usage_round = |call: &str| {
        Turn::Events(vec![
            event::tool_call(call, "work", json!({})),
            ProviderEvent::Response(None),
        ])
    };
    let provider = ScriptedRuntime::new([
        answer(&"f".repeat(1_600)),
        round("c1", 900),
        answer("summary one"),
        round("c2", 900),
        answer("summary two"),
        round("c3", 900),
        answer("summary three"),
        no_usage_round("c4"),
        round("c5", 900),
        Turn::Events(vec![event::text("done"), event::response(900, 0)]),
    ]);
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output(&"w".repeat(800))) }));
    let session = small_session(&provider, vec![work], &store).await;
    session.send(text("start"), turn("t1")).unwrap().await.unwrap();

    session
        .send(text("go on"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    let blocks = session.history().await.unwrap().blocks;
    let count = |kind: &str| kinds(&blocks).iter().filter(|each| *each == kind).count();
    assert_eq!(count("compaction_boundary"), 3);
    assert_eq!(count("resume"), 3);
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test(flavor = "local")]
async fn a_turn_whose_compactions_free_no_tokens_stops_at_three_consecutive_passes() {
    // Each pass produces a summary larger than the 500-token pre-pass estimate
    // (`no_gain`), so no `resume` block is appended. Those passes still count
    // toward the three-pass consecutive limit.
    let round = |call: &str| {
        Turn::Events(vec![
            event::tool_call(call, "work", json!({})),
            event::response(500, 0),
        ])
    };
    let bloated_summary = || answer(&"s".repeat(2_400));
    let provider = ScriptedRuntime::new([
        answer("ready"),
        round("c1"),
        bloated_summary(),
        round("c2"),
        bloated_summary(),
        round("c3"),
        bloated_summary(),
        round("c4"),
        Turn::Events(vec![event::text("done"), event::response(500, 0)]),
    ]);
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output("ok")) }));
    let session = small_session(&provider, vec![work], &store).await;
    session.send(text("start"), turn("t1")).unwrap().await.unwrap();

    session
        .send(text("go on"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    let blocks = session.history().await.unwrap().blocks;
    let count = |kind: &str| kinds(&blocks).iter().filter(|each| *each == kind).count();
    assert_eq!(count("compaction_boundary"), 3);
    assert_eq!(count("resume"), 0);
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test(flavor = "local")]
async fn a_compaction_copy_uses_compaction_runtime_keeps_affinity_and_clamps_persistent_effort_to_low()
{
    let mut model = small_model();
    model.model.thinking = vec![ThinkingCapability::Effort {
        efforts: vec![
            "low".to_owned(),
            "medium".to_owned(),
            "high".to_owned(),
            "xhigh".to_owned(),
            "persistent".to_owned(),
        ],
        summaries: Vec::new(),
        default_summary: None,
    }];
    model.thinking = Some(ThinkingConfig::Effort {
        effort: "persistent".to_owned(),
        summary: None,
    });

    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            event::tool_call("c1", "work", json!({})),
            event::response(900, 0),
        ]),
        answer("compact summary"),
        Turn::Events(vec![event::text("done"), event::response(200, 0)]),
    ])
    .with_model_wire(ModelWire {
        reasoning_effort_updates: true,
        ..ModelWire::default()
    });
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output(&"w".repeat(800))) }));
    let mut runtime = test_runtime(vec![work]);
    runtime.affinity = Some("shared-cache-key".to_owned());
    let session = start_on(&provider, runtime, &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model),
            runtime: None,
        })
        .unwrap();

    session
        .send(text("run the long task"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    assert_eq!(provider.remaining(), 0);
    assert_eq!(provider.compaction_clones(), 1);

    let requests = provider.requests();
    assert_eq!(requests.len(), 3);

    let persistent = Some(ThinkingConfig::Effort {
        effort: "persistent".to_owned(),
        summary: None,
    });
    let low = Some(ThinkingConfig::Effort {
        effort: "low".to_owned(),
        summary: None,
    });

    // Request 0: parent turn starts on persistent with no baseline yet.
    assert_eq!(requests[0].purpose, RequestPurpose::Turn);
    assert_eq!(requests[0].affinity.as_deref(), Some("shared-cache-key"));
    assert_eq!(requests[0].thinking, persistent);
    assert_eq!(requests[0].baseline_thinking, None);

    // Request 1: compaction copy borrows transport via `for_compaction`, keeps
    // `turn_id` and `affinity`, pins top-level `baseline_thinking` to
    // persistent so `meta_json` stays identical, and clamps effort to `low`
    // via an in-band `ReasoningUpdate`.
    assert_eq!(requests[1].purpose, RequestPurpose::Compaction);
    assert_eq!(requests[1].turn_id, requests[0].turn_id);
    assert_eq!(requests[1].affinity.as_deref(), Some("shared-cache-key"));
    assert_eq!(requests[1].thinking, low);
    assert_eq!(requests[1].baseline_thinking, persistent);
    assert_eq!(
        requests[1].items.last(),
        Some(&InferenceItem::ReasoningUpdate {
            effort: "low".to_owned(),
        })
    );

    // Request 2: parent session stays on persistent; its kept tool round after
    // the boundary pins baseline_thinking to persistent with no reasoning
    // update appended.
    assert_eq!(requests[2].purpose, RequestPurpose::Turn);
    assert_eq!(requests[2].turn_id, requests[0].turn_id);
    assert_eq!(requests[2].affinity.as_deref(), Some("shared-cache-key"));
    assert_eq!(requests[2].thinking, persistent);
    assert_eq!(requests[2].baseline_thinking, persistent);
    assert!(
        !requests[2]
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::ReasoningUpdate { .. }))
    );
}

#[tokio::test(flavor = "local")]
async fn a_compaction_copy_falls_back_to_lowest_effort_without_low_and_leaves_fixed_efforts_alone()
{
    // Without `low` in the catalog, clamping `persistent` falls back to the
    // lowest listed non-persistent effort (`minimal`), not `xhigh`.
    let mut model = small_model();
    model.model.thinking = vec![ThinkingCapability::Effort {
        efforts: vec![
            "minimal".to_owned(),
            "medium".to_owned(),
            "xhigh".to_owned(),
            "persistent".to_owned(),
        ],
        summaries: Vec::new(),
        default_summary: None,
    }];
    model.thinking = Some(ThinkingConfig::Effort {
        effort: "persistent".to_owned(),
        summary: None,
    });

    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            event::tool_call("c1", "work", json!({})),
            event::response(900, 0),
        ]),
        answer("compact summary"),
        Turn::Events(vec![event::text("done"), event::response(200, 0)]),
    ])
    .with_model_wire(ModelWire {
        reasoning_effort_updates: true,
        ..ModelWire::default()
    });
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output(&"w".repeat(800))) }));
    let session = start(&provider, vec![work], &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model),
            runtime: None,
        })
        .unwrap();

    session
        .send(text("run without low"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests[1].purpose, RequestPurpose::Compaction);
    assert_eq!(
        requests[1].thinking,
        Some(ThinkingConfig::Effort {
            effort: "minimal".to_owned(),
            summary: None,
        })
    );
    assert_eq!(
        requests[1].items.last(),
        Some(&InferenceItem::ReasoningUpdate {
            effort: "minimal".to_owned(),
        })
    );

    // Non-persistent fixed efforts are left untouched on compaction copies.
    let mut fixed_model = small_model();
    fixed_model.model.thinking = vec![ThinkingCapability::Effort {
        efforts: vec![
            "low".to_owned(),
            "medium".to_owned(),
            "high".to_owned(),
            "xhigh".to_owned(),
            "persistent".to_owned(),
        ],
        summaries: Vec::new(),
        default_summary: None,
    }];
    let high = Some(ThinkingConfig::Effort {
        effort: "high".to_owned(),
        summary: None,
    });
    fixed_model.thinking = high.clone();

    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            event::tool_call("c1", "work", json!({})),
            event::response(900, 0),
        ]),
        answer("compact summary"),
        Turn::Events(vec![event::text("done"), event::response(200, 0)]),
    ])
    .with_model_wire(ModelWire {
        reasoning_effort_updates: true,
        ..ModelWire::default()
    });
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output(&"w".repeat(800))) }));
    let session = start(&provider, vec![work], &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(fixed_model),
            runtime: None,
        })
        .unwrap();

    session
        .send(text("run the fixed-effort task"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests[1].purpose, RequestPurpose::Compaction);
    assert_eq!(requests[1].thinking, high);
    assert_eq!(requests[1].baseline_thinking, high);
    assert!(
        !requests[1]
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::ReasoningUpdate { .. }))
    );
}

// One session and four scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_final_answer_over_the_threshold_ends_its_turn_and_the_next_send_compacts_first() {
    // The answer requests no tool and reports 900 tokens, over the
    // threshold of 500: the turn ends as answered, with no pass and no
    // request asking the model to go on and write it again.
    let provider = ScriptedRuntime::new([
        answer("first answer"),
        Turn::Events(vec![event::text("the report"), event::response(900, 0)]),
        answer("summary"),
        answer("welcome"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session
        .send(text(&"x".repeat(1_200)), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    session
        .send(text("write the report"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    assert_eq!(provider.requests().len(), 2);
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        ["user", "text", "response", "user", "text", "response"]
    );

    // The next send compacts before its turn, from the answer's usage, and
    // its request starts from the summary.
    session.send(text("thanks"), turn("t3")).unwrap().await.unwrap();

    let requests = provider.requests();
    let copies: Vec<bool> = requests.iter().map(is_copy).collect();
    assert_eq!(copies, [false, false, true, false]);
    let next = &requests[3];
    assert_eq!(next.items.first(), Some(&user_item(COMPACTION_NOTE)));
    assert!(next.items.contains(&summary_item("summary")));
    assert!(
        next.items.ends_with(&[user_item("thanks")]),
        "{:#?}",
        next.items
    );
    assert!(!kinds(&session.history().await.unwrap().blocks).iter().any(|kind| kind == "resume"));
}

#[tokio::test(flavor = "local")]
async fn a_switch_to_a_smaller_window_compacts_with_the_model_before_it() {
    let provider = ScriptedRuntime::new([
        answer(&"f".repeat(1_400)),
        answer(&"s".repeat(1_400)),
        answer("summary by the large model"),
        answer("third"),
        answer("fourth"),
    ]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig {
        compaction: CompactionConfig::default(),
        ..SessionConfig::default()
    };
    let session = start(&provider, Vec::new(), &store, config).await;
    session.send(text("a"), turn("t1")).unwrap().await.unwrap();
    session.send(text("b"), turn("t2")).unwrap().await.unwrap();
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();

    session
        .send(text("short"), turn("t3"))
        .unwrap()
        .await
        .unwrap();
    // A switch back to the larger window compacts nothing.
    session
        .update_model(ModelSwitch {
            model: Box::new(test_model()),
            runtime: None,
        })
        .unwrap();
    session
        .send(text("more"), turn("t4"))
        .unwrap()
        .await
        .unwrap();

    let requests = provider.requests();
    let models: Vec<(&str, bool)> = requests
        .iter()
        .map(|request| (request.model_id.as_str(), is_copy(request)))
        .collect();
    assert_eq!(
        models,
        [
            ("test-model", false),
            ("test-model", false),
            ("test-model", true),
            ("small-model", false),
            ("test-model", false)
        ]
    );
}

/// An answer of 350 estimated tokens.
fn long_answer() -> Turn {
    answer(&"s".repeat(1_400))
}

/// A session with two short messages, answered by [`long_answer`]s that
/// the provider plays first, and a recorded switch to the 1,000-token
/// window, which compacts before it lands.
async fn switching_to_a_smaller_window(provider: &ScriptedRuntime, store: &Rc<MemoryTreeStore>) -> AgentSession {
    let config = SessionConfig {
        compaction: CompactionConfig::default(),
        ..SessionConfig::default()
    };
    let session = start(provider, Vec::new(), store, config).await;
    for (message, id) in [("a", "t1"), ("b", "t2")] {
        session.send(text(message), turn(id)).unwrap().await.unwrap();
    }
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();
    session
}

// One session and five scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_send_whose_switch_fails_to_compact_keeps_its_message_in_a_turn_that_resume_finishes() {
    let provider = ScriptedRuntime::new([
        long_answer(),
        long_answer(),
        expired_key(),
        answer("summary by the large model"),
        answer("third"),
    ]);
    let store = MemoryTreeStore::new();
    let session = switching_to_a_smaller_window(&provider, &store).await;

    let failed = session.send(text("short"), turn("t3")).unwrap().await;

    assert_eq!(failed.unwrap_err().code.as_deref(), Some("auth_expired"));
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        ["user", "text", "response", "user", "text", "response", "user", "error"]
    );
    let Some(Block::Error(error)) = blocks.last() else {
        unreachable!("the kinds end with an error");
    };
    assert!(!error.outside_turn, "{error:?}");

    session.resume(None).unwrap().await.unwrap();

    // Resume lands the switch again, and the message reaches the new model.
    let requests = provider.requests();
    let models: Vec<(&str, bool)> = requests
        .iter()
        .map(|request| (request.model_id.as_str(), is_copy(request)))
        .collect();
    assert_eq!(
        models,
        [
            ("test-model", false),
            ("test-model", false),
            ("test-model", true),
            ("test-model", true),
            ("small-model", false)
        ]
    );
    assert_eq!(requests[4].items.last(), Some(&user_item("short")));
}

// One session and three scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_send_stopped_while_its_switch_compacts_keeps_its_message_before_the_stop() {
    let provider = ScriptedRuntime::new([long_answer(), long_answer(), Turn::pending()]);
    let store = MemoryTreeStore::new();
    let session = switching_to_a_smaller_window(&provider, &store).await;
    let running = session.send(text("short"), turn("t3")).unwrap();
    until(|| provider.requests().len() == 3).await;

    let stopped = session.abort().await;

    assert_eq!(stopped.target, Some(AbortTarget::ActiveCompaction));
    assert_eq!(running.await, Ok(ActionEnd::Aborted));
    // Nothing of the answer showed: the message goes back to the composer.
    let given_back = stopped.given_back.expect("the stop gives the message back");
    assert_eq!(given_back.id, turn("t3"));
    assert_eq!(given_back.content, text("short"));
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        ["user", "text", "response", "user", "text", "response"]
    );
}

#[tokio::test(flavor = "local")]
async fn a_switch_inside_a_turn_to_a_smaller_window_compacts_with_the_model_before_it() {
    let provider = ScriptedRuntime::new([
        answer(&"f".repeat(3_600)),
        Turn::Events(vec![
            event::tool_call("call-1", "slow", json!({})),
            event::response(0, 0),
        ]),
        answer("summary by the large model"),
        answer("continued on the small model"),
    ]);
    let store = MemoryTreeStore::new();
    let (slow, releases, started) = gated_tool("slow");
    let config = SessionConfig {
        compaction: CompactionConfig::default(),
        ..SessionConfig::default()
    };
    let session = start(&provider, vec![slow], &store, config).await;
    session.send(text("a"), turn("t1")).unwrap().await.unwrap();
    let running = session.send(text(&"b".repeat(480)), turn("t2")).unwrap();
    started.await.unwrap();

    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();
    let _ = releases.borrow_mut().remove(0).send(());
    running.await.unwrap();

    // At the boundary after the tool, the model before the switch
    // summarized what the smaller window cannot hold; the same turn then
    // went on with the new model, after a `resume`.
    let requests = provider.requests();
    let models: Vec<(&str, bool)> = requests
        .iter()
        .map(|request| (request.model_id.as_str(), is_copy(request)))
        .collect();
    assert_eq!(
        models,
        [
            ("test-model", false),
            ("test-model", false),
            ("test-model", true),
            ("small-model", false)
        ]
    );
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        [
            "user",
            "text",
            "response",
            "user",
            "compaction_boundary",
            "tool_call:completed",
            "response",
            "compaction_marker",
            "resume",
            "text",
            "response"
        ]
    );
    let continuation = &requests[3];
    assert_eq!(
        item_kinds(&continuation.items),
        [
            "user_message",
            "user_message",
            "user_message",
            "user_message",
            "tool_use",
            "tool_result",
            "user_message"
        ]
    );
    assert_eq!(
        continuation.items[..4],
        boundary_items(&[(0, "a"), (3, &"b".repeat(480))], "summary by the large model")
    );
    assert_eq!(continuation.items.last(), Some(&user_item(RESUME_TEXT)));
}

#[tokio::test(flavor = "local")]
async fn a_message_that_came_during_the_compact_action_opens_the_next_turn() {
    let (summary, release) = gated_turn(vec![event::text("the summary"), event::response(0, 0)]);
    let (second_summary, second_release) =
        gated_turn(vec![event::text("another summary"), event::response(0, 0)]);
    let provider = ScriptedRuntime::new([
        answer("first"),
        answer("second"),
        summary,
        answer("read the steer"),
        answer("third"),
        second_summary,
        answer("read the message"),
    ]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig {
        compaction: CompactionConfig::default(),
        ..SessionConfig::default()
    };
    let session = start(&provider, Vec::new(), &store, config).await;
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    session
        .send(long_message(), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    let compacting = session.compact().unwrap();
    until(|| provider.requests().len() == 3).await;
    session
        .steer(text("mind the tests"), BlockId::try_from("s1").unwrap())
        .unwrap();
    let _ = release.send(());
    compacting.await.unwrap();

    // The steer opens the turn after the pass, as its message.
    session.settled().await;
    let blocks = session.history().await.unwrap().blocks;
    let boundary = blocks
        .iter()
        .position(|block| matches!(block, Block::CompactionBoundary(_)))
        .unwrap();
    let opened = blocks
        .iter()
        .position(|block| matches!(block, Block::User(user) if user.turn_id.as_str() == "s1"))
        .unwrap();
    assert!(boundary < opened);
    assert_eq!(kinds(&blocks).last().map(String::as_str), Some("response"));
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    assert!(!is_copy(&requests[3]));
    assert!(format!("{:?}", requests[3]).contains("mind the tests"));

    session
        .send(long_message(), turn("t3"))
        .unwrap()
        .await
        .unwrap();
    let again = session.compact().unwrap();
    until(|| provider.requests().len() == 6).await;
    session
        .accept_agent_message(Notice::Message, agent_message("m1"))
        .await
        .unwrap();
    let _ = second_release.send(());
    again.await.unwrap();
    session.settled().await;

    // The waiting message reached the model after the pass.
    let requests = provider.requests();
    assert_eq!(requests.len(), 7);
    assert!(!is_copy(&requests[6]));
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks)
            .last()
            .map(String::as_str),
        Some("response")
    );
}

#[tokio::test(flavor = "local")]
async fn a_summary_that_exceeds_the_context_down_to_one_block_fails_the_action_with_its_failure_record()
{
    let provider = ScriptedRuntime::new([
        answer("old answer"),
        answer("recent answer"),
        too_long(),
        too_long(),
        too_long(),
        too_long(),
        answer("recovered"),
        answer("summary"),
        answer("fourth answer"),
        too_long(),
        too_long(),
        too_long(),
        too_long(),
        too_long(),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    let errors = Rc::new(RefCell::new(Vec::new()));
    let _listener = session.subscribe({
        let errors = errors.clone();
        move |event| {
            if let SessionEvent::Error { report } = event {
                errors.borrow_mut().push(report.clone());
            }
        }
    });
    session
        .send(long_message(), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    session
        .send(text(&"y".repeat(400)), turn("t2"))
        .unwrap()
        .await
        .unwrap();
    let before = session.history().await.unwrap();

    let failed = session.compact().unwrap().await;

    // The whole history, then what the second request carried, four
    // blocks, then their first two, then the first alone, each with the
    // instruction joined to a message that ends it: the overflow fails the
    // action, reported once, and the history gains only its failure record.
    let failure = failed.unwrap_err();
    assert_eq!(failure.code.as_deref(), Some("context_length_exceeded"));
    assert_eq!(*errors.borrow(), [*failure]);
    assert_eq!(summary_sizes(&provider), [5, 3, 3, 1]);
    assert_failure_recorded(&session, &before).await;
    // The session goes on.
    session
        .send(text("recover"), turn("t3"))
        .unwrap()
        .await
        .unwrap();

    // After a boundary, the window shrinks down to the boundary and the
    // block after it, the kept answer, and then fails the same way. The
    // boundary goes after the first message, the end of the latest request
    // that leaves 150 estimated tokens of recent work after it.
    session.compact().unwrap().await.unwrap();
    session
        .send(text(&"z".repeat(400)), turn("t4"))
        .unwrap()
        .await
        .unwrap();
    let before = session.history().await.unwrap();

    let failed = session.compact().unwrap().await;

    assert_eq!(
        failed.unwrap_err().code.as_deref(),
        Some("context_length_exceeded")
    );
    // The boundary replays as three messages: the note, the first message
    // it kept, and the summary.
    // The pass between asked once, with the whole history, seven items.
    assert_eq!(summary_sizes(&provider), [5, 3, 3, 1, 7, 11, 9, 7, 5, 5]);
    assert_failure_recorded(&session, &before).await;
}

/// The history is `before` with one failure record after it, whose code says
/// the summary request exceeded the context.
async fn assert_failure_recorded(session: &AgentSession, before: &TranscriptSnapshot) {
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(blocks[..blocks.len() - 1], before.blocks[..]);
    let Some(Block::Error(error)) = blocks.last() else {
        panic!("no failure record: {:?}", kinds(&blocks));
    };
    assert_eq!(error.code.as_deref(), Some("context_length_exceeded"));
}

#[tokio::test(flavor = "local")]
async fn a_retry_over_the_threshold_compacts_before_it_reruns_and_a_stop_during_that_pass_leaves_no_boundary()
 {
    let question = format!("old question {}", "x".repeat(3_200));
    let provider = ScriptedRuntime::new([
        answer("old answer"),
        answer("bad answer"),
        // The first restored session: the summary, then the rerun.
        answer("retry summary"),
        answer("retried answer"),
        // The second: a summary that ends only when it is stopped.
        Turn::pending(),
    ]);
    let store = MemoryTreeStore::new();
    let written = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    written
        .send(text(&question), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    written
        .send(text("retry this"), turn("t2"))
        .unwrap()
        .await
        .unwrap();
    let session = restore_compacting(&store, &provider).await;

    session.retry().unwrap().await.unwrap();

    // Rewound to its message, the history is over the threshold: the pass asks
    // with the rerun's request and the instruction joined to its message, and
    // summarizes what the first request carried before the rerun.
    //
    // The rerun's request starts with the summary and that request's answer.
    let requests = provider.requests();
    let [summary, rerun] = &requests[2..] else {
        panic!("{requests:?}");
    };
    assert_eq!(
        summary.items.as_ref(),
        [
            user_item(&question),
            answer_item("small-model", "old answer"),
            instructed_item("retry this"),
        ]
    );
    assert_eq!(
        rerun.items.as_ref(),
        [
            boundary_items(&[(0, within_words(0, &question))], "retry summary"),
            vec![
                answer_item("small-model", "old answer"),
                user_item("retry this"),
            ],
        ]
        .concat()
    );
    assert_eq!(rerun.turn_id, "t2");
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "user",
            "compaction_marker",
            "text",
            "response"
        ]
    );

    let stopped_session = restore_compacting(&store, &provider).await;
    let retrying = stopped_session.retry().unwrap();
    until(|| provider.requests().len() == 5).await;
    let stopped = stopped_session.abort().await;

    assert_eq!(stopped.target, Some(AbortTarget::ActiveCompaction));
    assert_eq!(retrying.await, Ok(ActionEnd::Aborted));
    // The rewind stays, with the stop and no boundary; the rerun's request
    // never went out.
    assert_eq!(
        kinds(&stopped_session.history().await.unwrap().blocks),
        ["user", "text", "response", "user", "abort"]
    );
    assert_eq!(provider.requests().len(), 5);
}

#[tokio::test(flavor = "local")]
async fn a_resume_over_the_threshold_keeps_the_stopped_message_after_the_summary_and_a_stop_during_that_pass_leaves_no_boundary()
 {
    let old_answer = format!("old answer {}", "a".repeat(1_200));
    let question = format!("question {}", "q".repeat(2_400));
    let partial = format!("partial answer {}", "y".repeat(300));
    let provider = ScriptedRuntime::new([
        answer(&old_answer),
        answer("summary one"),
        partial_then_hang(&partial),
        // The first restored session: the summary, then the continuation.
        answer("resume summary"),
        answer("continued after the summary"),
        // The second: a summary that ends only when it is stopped.
        Turn::pending(),
    ]);
    let store = MemoryTreeStore::new();
    let written = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    written
        .send(text("old question"), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    written.compact().unwrap().await.unwrap();
    let running = written.send(text(&question), turn("t2")).unwrap();
    until(|| {
        let held = written.transcript();
        held.start + held.blocks.len() == 7
    })
    .await;
    written.abort().await;
    running.await.unwrap();
    let session = restore_compacting(&store, &provider).await;

    session.resume(None).unwrap().await.unwrap();

    // No request was answered since the last pass, so the window ends before
    // the stopped message: the pass summarizes the summary and the answer kept
    // with it.
    //
    // The model reads the message as the user wrote it, what it wrote before
    // the stop and the resume after the new summary.
    let requests = provider.requests();
    let [summary, continuation] = &requests[3..] else {
        panic!("{requests:?}");
    };
    // The summary request is the continuation's, with the instruction
    // joined to the resume; the first boundary's kept message, the old
    // question, stays kept.
    assert_eq!(
        summary.items.as_ref(),
        [
            boundary_items(&[(0, "old question")], "summary one"),
            vec![
                answer_item("small-model", &old_answer),
                user_item(&question),
                answer_item("small-model", &partial),
                instructed_item(RESUME_TEXT),
            ],
        ]
        .concat()
    );
    assert_eq!(
        continuation.items.as_ref(),
        [
            boundary_items(&[(0, "old question")], "resume summary"),
            vec![
                user_item(&question),
                answer_item("small-model", &partial),
                user_item(RESUME_TEXT),
            ],
        ]
        .concat()
    );
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "compaction_marker",
            "compaction_boundary",
            "user",
            "text",
            "abort",
            "resume",
            "compaction_marker",
            "text",
            "response"
        ]
    );
    assert!(matches!(&blocks[8], Block::Abort(abort) if abort.is_resumed));

    let stopped_session = restore_compacting(&store, &provider).await;
    let resuming = stopped_session.resume(None).unwrap();
    until(|| provider.requests().len() == 6).await;
    let stopped = stopped_session.abort().await;

    assert_eq!(stopped.target, Some(AbortTarget::ActiveCompaction));
    assert_eq!(resuming.await, Ok(ActionEnd::Aborted));
    let blocks = stopped_session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "compaction_marker",
            "user",
            "text",
            "abort",
            "resume",
            "abort"
        ]
    );
    assert!(matches!(&blocks[7], Block::Abort(abort) if abort.is_resumed));
    assert_eq!(provider.requests().len(), 6);
}

#[tokio::test(flavor = "local")]
async fn input_too_large_for_the_model_on_its_own_is_never_summarized_and_its_refused_request_fails_the_turn()
 {
    let provider = ScriptedRuntime::new([
        answer("first"),
        answer("summary of one"),
        too_long(),
        answer("summary of the first answer"),
        too_long(),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session
        .send(text("one"), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    // Twice the model's window.
    let huge = "h".repeat(8_000);

    let failed = session.send(text(&huge), turn("t2")).unwrap().await;

    // The pass before the turn summarized what the first request carried; the
    // pass after the refusal found no answered request since, and summarized
    // what came before the message.
    //
    // Neither summary request carried the message; each request of the turn
    // carried it after a summary, and the second refusal failed the turn.
    assert_eq!(
        failed.unwrap_err().code.as_deref(),
        Some("context_length_exceeded")
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 5, "{requests:?}");
    let message = user_item(&huge);
    assert!(
        requests
            .iter()
            .filter(|request| is_copy(request))
            .all(|request| !request.items.contains(&message))
    );
    assert_eq!(
        requests[2].items.as_ref(),
        [
            boundary_items(&[(0, "one")], "summary of one"),
            vec![answer_item("small-model", "first"), message.clone()],
        ]
        .concat()
    );
    assert_eq!(
        requests[4].items.as_ref(),
        [
            boundary_items(&[(0, "one")], "summary of the first answer"),
            vec![message],
        ]
        .concat()
    );
    // The message stays where it was, before the failure.
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "compaction_boundary",
            "user",
            "compaction_marker",
            "compaction_marker",
            "error"
        ]
    );
}

#[tokio::test(flavor = "local")]
async fn a_resume_with_a_pending_switch_to_a_smaller_window_unwinds_then_compacts_once_with_the_model_before_it()
 {
    let old_answer = format!("old answer {}", "x".repeat(3_200));
    let provider = ScriptedRuntime::new([
        answer(&old_answer),
        answer("second answer"),
        partial_then_hang("partial answer"),
        answer("switch summary"),
        answer("continued after the switch"),
    ]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig {
        compaction: only_when_asked(),
        ..SessionConfig::default()
    };
    let written = start(&provider, Vec::new(), &store, config).await;
    written
        .send(text("old question"), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    written
        .send(text("second question"), turn("t2"))
        .unwrap()
        .await
        .unwrap();
    let running = written.send(text("follow-up"), turn("t3")).unwrap();
    until(|| {
        let held = written.transcript();
        held.start + held.blocks.len() == 8
    })
    .await;
    written.abort().await;
    running.await.unwrap();
    let session = restore_compacting(&store, &provider).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();

    session.resume(None).unwrap().await.unwrap();

    // One pass, with the model before the switch; the new model continues.
    let requests = provider.requests();
    let [summary, continuation] = &requests[3..] else {
        panic!("{requests:?}");
    };
    assert!(is_copy(summary) && !is_copy(continuation));
    assert_eq!(summary.model_id, "test-model");
    assert_eq!(continuation.model_id, "small-model");
    assert_eq!(
        continuation.items.as_ref(),
        [
            boundary_items(&[(0, "old question"), (3, "second question")], "switch summary"),
            vec![
                answer_item("test-model", "second answer"),
                user_item("follow-up"),
                answer_item("test-model", "partial answer"),
                user_item(RESUME_TEXT),
            ],
        ]
        .concat()
    );
    // The unwind kept the stop, the switch's pass summarized what the
    // second request carried, and the one `resume` block follows the
    // marker.
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        [
            "user",
            "text",
            "response",
            "user",
            "compaction_boundary",
            "text",
            "response",
            "user",
            "text",
            "abort",
            "compaction_marker",
            "resume",
            "text",
            "response"
        ]
    );
    let (Block::CompactionBoundary(boundary), Block::CompactionMarker(marker)) =
        (&blocks[4], &blocks[10])
    else {
        unreachable!();
    };
    assert_eq!(marker.boundary_id, boundary.id);
    assert!(matches!(&blocks[9], Block::Abort(abort) if abort.is_resumed));
}

#[tokio::test(flavor = "local")]
async fn a_round_whose_usage_with_its_cache_reaches_the_threshold_summarizes_what_its_request_carried_and_its_tool_never_runs_again()
 {
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            event::tool_call("call-1", "count", json!({})),
            // Only the cache write puts the usage over the threshold of 500.
            ProviderEvent::Response(Some(TokenUsage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: 0,
                cache_write_tokens: 850,
            })),
        ]),
        answer("tool summary"),
        answer("continued"),
    ]);
    let store = MemoryTreeStore::new();
    let (count, runs) = counted("count", "counted");
    let session = small_session(&provider, vec![count], &store).await;

    session
        .send(text("use the tool"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    assert_eq!(runs.get(), 1);
    let requests = provider.requests();
    let [_, summary, continuation] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    // The summary request carries the call and its result, the instruction
    // after them as a message of its own, which a provider puts in the results'
    // message.
    //
    // The pass summarizes what the round's request carried, the call and its
    // result are kept, and the model continues after them.
    let [message, call, result, instruction] = summary.items.as_ref() else {
        panic!("{:?}", summary.items);
    };
    assert_eq!(
        [message, instruction],
        [
            &user_item("use the tool"),
            &user_item(COMPACTION_SUMMARY_INSTRUCTION)
        ]
    );
    assert_eq!(item_kinds(&[call.clone(), result.clone()]), ["tool_use", "tool_result"]);
    assert_eq!(
        item_kinds(&continuation.items),
        [
            "user_message",
            "user_message",
            "user_message",
            "tool_use",
            "tool_result",
            "user_message"
        ]
    );
    assert_eq!(
        continuation.items[..3],
        boundary_items(&[(0, "use the tool")], "tool summary")
    );
    assert!(matches!(
        &continuation.items[4],
        InferenceItem::ToolResult { output, .. } if *output == sent_texts(&["counted"])
    ));
    assert_eq!(continuation.items[5], user_item(RESUME_TEXT));
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        [
            "user",
            "compaction_boundary",
            "tool_call:completed",
            "response",
            "compaction_marker",
            "resume",
            "text",
            "response"
        ]
    );
    // The usage is recorded with its cache, and no request carries it.
    assert!(
        matches!(&blocks[3], Block::Response(response) if response.usage.is_some_and(|usage| usage.cache_write_tokens == 850))
    );
}

// Two turns of one scripted request each: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_response_without_usage_compacts_nothing_and_leaves_the_estimate_on_the_usage_before_it() {
    // The second response reports no usage, as Claude Code's does when its
    // stream held no call's own count: it is recorded without one, starts no
    // pass, and the estimate stays anchored on the first response's 400
    // tokens, never on none.
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![event::text("one"), event::response(400, 0)]),
        Turn::Events(vec![event::text("two"), ProviderEvent::Response(None)]),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, vec![], &store).await;
    session.send(text("first"), turn("t1")).unwrap().await.unwrap();

    session.send(text("second"), turn("t2")).unwrap().await.unwrap();

    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        ["user", "text", "response", "user", "text", "response"]
    );
    assert!(matches!(&blocks[5], Block::Response(response) if response.usage.is_none()));
    let usage = session.context_usage().await.unwrap();
    assert!(usage.tokens > 400, "{usage:?}");
    assert_eq!(provider.remaining(), 0);
}

// One turn of three scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_response_that_reports_more_input_than_the_models_window_triggers_compaction() {
    // A vendor backend may accept prompts past the catalog's declared window
    // (1,100 input tokens on a 1,000-token window): the response still crosses
    // the 500-token threshold and triggers compaction rather than letting the
    // conversation grow unchecked.
    let over_window = TokenUsage {
        input_tokens: 100,
        output_tokens: 1,
        cache_read_tokens: 600,
        cache_write_tokens: 400,
    };
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            event::tool_call("call-1", "count", json!({})),
            ProviderEvent::Response(Some(over_window)),
        ]),
        answer("summary"),
        answer("continued"),
    ]);
    let store = MemoryTreeStore::new();
    let (count, runs) = counted("count", "counted");
    let session = small_session(&provider, vec![count], &store).await;

    session
        .send(text("use the tool"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    assert_eq!(runs.get(), 1);
    assert_eq!(provider.remaining(), 0);
    let blocks = session.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&blocks),
        [
            "user",
            "compaction_boundary",
            "tool_call:completed",
            "response",
            "compaction_marker",
            "resume",
            "text",
            "response",
        ]
    );
}

// Two turns of three scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_final_answer_over_the_models_window_anchors_usage_and_preflight_compacts() {
    let over_window = TokenUsage {
        input_tokens: 100,
        output_tokens: 1,
        cache_read_tokens: 600,
        cache_write_tokens: 400,
    };
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            event::text("big answer"),
            ProviderEvent::Response(Some(over_window)),
        ]),
        answer("preflight summary"),
        answer("next answer"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;

    session
        .send(text("start"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    let usage = session.context_usage().await.unwrap();
    assert_eq!(usage.tokens, 1_101);
    assert_eq!(usage.window, Some(1_000));
    assert_eq!(usage.compact_from, Some(500));

    session
        .send(text("follow up"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    assert_eq!(provider.remaining(), 0);
    let blocks = session.history().await.unwrap().blocks;
    assert!(kinds(&blocks).iter().any(|kind| kind == "compaction_boundary"));
}

#[tokio::test(flavor = "local")]
async fn a_pass_with_nothing_to_summarize_but_the_last_summary_sends_no_request() {
    let provider = ScriptedRuntime::new([
        answer("first answer"),
        answer("summary one"),
        Turn::Events(vec![event::error(
            "the key expired",
            Some(ErrorCode::AuthExpired),
        )]),
        answer("summary two"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;

    session.compact().unwrap().await.unwrap();

    assert!(provider.requests().is_empty());
    assert!(session.history().await.unwrap().blocks.is_empty());
    assert_eq!(session.phase(), SessionPhase::Idle);

    // A turn fails after a pass. With no request answered since, the next
    // pass summarizes the summary and the answer kept with it, and keeps
    // the failed message: the pass after it would hold the last summary
    // alone.
    session
        .send(text("one"), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    session.compact().unwrap().await.unwrap();
    let failed = session.send(text("two"), turn("t2")).unwrap().await;
    assert!(failed.is_err());
    session.compact().unwrap().await.unwrap();
    session.compact().unwrap().await.unwrap();

    assert_eq!(provider.requests().len(), 4);
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "compaction_marker",
            "compaction_boundary",
            "user",
            "error",
            "compaction_marker"
        ]
    );
}

#[tokio::test(flavor = "local")]
async fn a_context_source_sees_only_its_blocks_after_the_last_boundary_and_tells_the_model_again() {
    let provider = ScriptedRuntime::new([
        answer("first answer"),
        answer("second answer"),
        answer("summary"),
        answer("third answer"),
    ]);
    let store = MemoryTreeStore::new();
    let runtime = TestRuntime {
        execution: Some("Runs on the Cloud."),
        ..test_runtime(Vec::new())
    };
    let seen = runtime.seen.clone();
    let session = start_on(&provider, runtime, &store, SessionConfig::default()).await;

    for (message, id) in [("one", "t1"), ("two", "t2")] {
        session
            .send(text(message), turn(id))
            .unwrap()
            .await
            .unwrap();
    }
    session.compact().unwrap().await.unwrap();
    session
        .send(text("three"), turn("t3"))
        .unwrap()
        .await
        .unwrap();

    // Told once before the first request; the summary replaced that block,
    // so after the pass the source is shown nothing and tells it again.
    let told = vec!["execution: Runs on the Cloud.".to_owned()];
    assert_eq!(*seen.borrow(), [vec![], told.clone(), vec![]]);
    let blocks = session.history().await.unwrap().blocks;
    let contexts: Vec<_> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::Context(context) => Some((context.source.as_str(), context.text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        contexts,
        [
            ("execution", "Runs on the Cloud."),
            ("execution", "Runs on the Cloud.")
        ]
    );
    let last = provider.requests().pop().unwrap();
    assert!(
        format!("{:?}", last.items).contains("Runs on the Cloud."),
        "{:?}",
        last.items
    );
}

#[tokio::test(flavor = "local")]
async fn a_second_pass_folds_the_first_summary_in_and_a_restored_session_replays_only_the_last() {
    // Answers of about 300 tokens fill the 1,000-token window, whose
    // threshold is 500.
    let long = |name: &str| format!("{name} answer {}", "a".repeat(1_200));
    let provider = ScriptedRuntime::new([
        answer(&long("first")),
        answer(&long("second")),
        answer("summary one"),
        answer(&long("third")),
        answer("summary two"),
        answer("fourth answer"),
        answer("answer after the restore"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    for (message, id) in [("first", "t1"), ("second", "t2"), ("third", "t3")] {
        session.send(text(message), turn(id)).unwrap().await.unwrap();
    }

    session.send(text("fourth"), turn("t4")).unwrap().await.unwrap();

    // The second window starts at the first boundary: the first summary
    // folds into the second, nothing before it is summarized again, and the
    // messages the first boundary kept stay kept, before the next ones.
    let requests = provider.requests();
    let [.., third_request, second_summary, fourth_request] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert!(is_copy(second_summary));
    assert_eq!(
        second_summary.items.as_ref(),
        [
            third_request.items.to_vec(),
            vec![
                answer_item("small-model", &long("third")),
                instructed_item("fourth"),
            ]
        ]
        .concat()
    );
    assert_eq!(
        second_summary.items.as_ref(),
        [
            boundary_items(&[(0, "first"), (3, "second")], "summary one"),
            vec![
                answer_item("small-model", &long("second")),
                user_item("third"),
                answer_item("small-model", &long("third")),
                instructed_item("fourth"),
            ],
        ]
        .concat()
    );
    assert_eq!(
        fourth_request.items.as_ref(),
        [
            boundary_items(&[(0, "first"), (3, "second"), (7, "third")], "summary two"),
            vec![
                answer_item("small-model", &long("third")),
                user_item("fourth"),
            ],
        ]
        .concat()
    );

    // Restored from its checkpoint, the session replays from the last
    // boundary as well.
    let restored_store = store.copy();
    let (restored, _) = restore_session(
        restored_store.checkpoint(&root()).unwrap(),
        &restored_store,
        &provider,
        test_runtime(Vec::new()),
        Arc::new(FixedClock(Timestamp::UNIX_EPOCH)),
    ).await;
    restored
        .send(text("after the restore"), turn("t5"))
        .unwrap()
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(
        requests.last().unwrap().items.as_ref(),
        [
            fourth_request.items.to_vec(),
            vec![
                answer_item("small-model", "fourth answer"),
                user_item("after the restore"),
            ],
        ]
        .concat()
    );
}

#[tokio::test(flavor = "local")]
async fn input_that_arrives_during_a_pass_waits_outside_the_summary_for_the_first_request_after_it()
{
    let (first_summary, first_release) =
        gated_turn(vec![event::text("summary one"), event::response(0, 0)]);
    let (second_summary, second_release) =
        gated_turn(vec![event::text("summary two"), event::response(0, 0)]);
    let first_answer = format!("first answer {}", "f".repeat(1_600));
    let provider = ScriptedRuntime::new([
        answer(&first_answer),
        answer("second answer"),
        first_summary,
        answer("third answer"),
        answer("fourth answer"),
        second_summary,
        answer("fifth answer"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    // The third message leaves the 150 estimated tokens a 1,000-token
    // window keeps after the end of the second request, which the pass
    // ends at.
    let third = "z".repeat(600);
    let fourth = "w".repeat(200);
    for (message, id) in [("first", "t1"), ("second", "t2")] {
        session.send(text(message), turn(id)).unwrap().await.unwrap();
    }
    let third_turn = session.send(text(&third), turn("t3")).unwrap();
    until(|| provider.requests().len() == 3).await;

    // During the pass before t3's turn, a message waits in the queue and a
    // steer for t3.
    let fourth_turn = session.send(text(&fourth), turn("t4")).unwrap();
    session
        .steer(text("mind the tests"), BlockId::try_from("s1").unwrap())
        .unwrap();
    assert_eq!(session.phase(), SessionPhase::Compacting);
    assert_eq!(
        session.queued_messages(),
        [QueuedMessage {
            comments: Vec::new(),
            id: turn("t4"),
            content: text(&fourth),
            sent_by: None,
            labels: Labels::new(),
            assignment_id: Some(turn("t4")),
        }]
    );
    let steers = session.pending_steers();
    assert_eq!(steers.len(), 1);
    assert_eq!(steers[0].turn_id, turn("t3"));
    let _ = first_release.send(());
    third_turn.await.unwrap();
    fourth_turn.await.unwrap();

    // The summary holds neither; t3's first request carries the steer, and
    // t4 runs after t3.
    let requests = provider.requests();
    assert_eq!(
        item_kinds(&requests[2].items),
        ["user_message", "assistant_text", "user_message", "assistant_text", "user_message"]
    );
    assert_eq!(requests[2].items.last(), Some(&instructed_item(&third)));
    let steer = InferenceItem::UserSteer {
        content: sent_text("mind the tests"),
    };
    let after_first = [
        boundary_items(&[(0, "first"), (3, "second")], "summary one"),
        vec![
            answer_item("small-model", "second answer"),
            user_item(&third),
            steer,
        ],
    ]
    .concat();
    assert_eq!(requests[3].items.as_ref(), after_first.as_slice());
    assert_eq!(
        requests[4].items.as_ref(),
        [
            after_first.clone(),
            vec![
                answer_item("small-model", "third answer"),
                user_item(&fourth),
            ],
        ]
        .concat()
    );

    // During a `compact` action, a message waits in the queue, and its turn
    // starts from the new summary, which keeps the steer as a message of
    // its own.
    let compacting = session.compact().unwrap();
    until(|| provider.requests().len() == 6).await;
    let fifth_turn = session.send(text("after the pass"), turn("t5")).unwrap();
    assert_eq!(session.phase(), SessionPhase::Compacting);
    assert_eq!(session.queued_messages().len(), 1);
    let _ = second_release.send(());
    compacting.await.unwrap();
    fifth_turn.await.unwrap();

    assert_eq!(
        provider.requests()[6].items.as_ref(),
        [
            // Newest first within the 100 tokens a 1,000-token window keeps,
            // each with its index: the fourth message (52 tokens) and the
            // steer (5) whole, the third cut to the 43 left, and the first two
            // left to the summary.
            boundary_items(
                &[(7, &third[..167]), (9, "mind the tests"), (12, &fourth)],
                "summary two"
            ),
            vec![
                answer_item("small-model", "fourth answer"),
                user_item("after the pass"),
            ],
        ]
        .concat()
    );
}

/// A question of 101 estimated tokens that starts with `name`.
fn question(name: &str) -> String {
    format!("{name} {}", "q".repeat(400))
}

#[tokio::test(flavor = "local")]
async fn an_edit_before_or_after_compaction_boundaries_replays_only_the_summaries_of_what_it_keeps()
{
    let provider = ScriptedRuntime::new([
        answer("answer A"),
        answer("answer B"),
        answer("summary one"),
        answer("answer C"),
        answer("summary two"),
        // One answer for each replacement, in the order below.
        answer("replaced A"),
        answer("replaced B"),
        answer("replaced C"),
    ]);
    let store = MemoryTreeStore::new();
    let written = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    for name in ["A", "B"] {
        written
            .send(text(&question(name)), turn(name))
            .unwrap()
            .await
            .unwrap();
    }
    written.compact().unwrap().await.unwrap();
    written
        .send(text(&question("C")), turn("C"))
        .unwrap()
        .await
        .unwrap();
    written.compact().unwrap().await.unwrap();
    // Each boundary stands where the content of the request before it
    // ended, so a message comes before the boundary of the pass that
    // followed its answer.
    let before = written.history().await.unwrap().blocks;
    assert_eq!(
        kinds(&before),
        [
            "user",
            "text",
            "response",
            "user",
            "compaction_boundary",
            "text",
            "response",
            "compaction_marker",
            "user",
            "compaction_boundary",
            "text",
            "response",
            "compaction_marker"
        ]
    );

    for (name, index, kept) in [
        ("A", 0, Vec::new()),
        (
            "B",
            3,
            vec![
                user_item(&question("A")),
                answer_item("small-model", "answer A"),
            ],
        ),
        (
            "C",
            8,
            [
                // B's question, cut to the 100 tokens of the user's words
                // a 1,000-token window keeps; A's is left to the summary.
                boundary_items(&[(3, within_words(3, &question("B")))], "summary one"),
                vec![answer_item("small-model", "answer B")],
            ]
            .concat(),
        ),
    ] {
        let session = restore_compacting(&store, &provider).await;
        let replacement = format!("{name}2");

        session
            .edit_and_send(edit_of(&session, name, "op1", &replacement).await)
            .await
            .unwrap();
        session.settled().await;

        // The summaries after the message went with it; one before it stands
        // for what it summarized.
        let blocks = session.history().await.unwrap().blocks;
        assert_eq!(blocks[..index], before[..index], "editing {name}");
        assert_eq!(kinds(&blocks[index..]), ["user", "text", "response"]);
        let expected = [kept, vec![user_item(&replacement)]].concat();
        assert_eq!(
            provider.requests().last().unwrap().items.as_ref(),
            expected.as_slice(),
            "editing {name}"
        );
    }
}

#[tokio::test(flavor = "local")]
async fn an_edit_that_cuts_a_marker_anchors_no_estimate_on_a_usage_measured_before_its_summary() {
    let provider = ScriptedRuntime::new([
        answer("answer A"),
        // Measured over the whole history, before the summary replaced A.
        Turn::Events(vec![event::text("answer B"), event::response(900, 0)]),
        Turn::Events(vec![event::error(
            "the key expired",
            Some(ErrorCode::AuthExpired),
        )]),
        answer("summary one"),
        answer("replaced C"),
    ]);
    let store = MemoryTreeStore::new();
    let written = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    for name in ["A", "B"] {
        written
            .send(text(&question(name)), turn(name))
            .unwrap()
            .await
            .unwrap();
    }
    let failed = written.send(text(&question("C")), turn("C")).unwrap().await;
    assert!(failed.is_err());
    // C was never answered: the pass summarizes what A's request carried,
    // the latest whose end leaves 150 estimated tokens after it, and keeps
    // A's answer, B and C after the boundary.
    written.compact().unwrap().await.unwrap();
    assert_eq!(
        kinds(&written.history().await.unwrap().blocks),
        [
            "user",
            "compaction_boundary",
            "text",
            "response",
            "user",
            "text",
            "response",
            "user",
            "error",
            "compaction_marker"
        ]
    );
    let session = restore_compacting(&store, &provider).await;

    session
        .edit_and_send(edit_of(&session, "C", "op1", "C2").await)
        .await
        .unwrap();
    session.settled().await;

    // The marker went with C, and B's usage, over the threshold of 500,
    // stays invalid: no pass runs before the replacement's turn. The one
    // summary request held the whole history, five items.
    assert_eq!(summary_sizes(&provider), [5]);
    assert_eq!(
        provider.requests().last().unwrap().items.as_ref(),
        [
            boundary_items(&[(0, within_words(0, &question("A")))], "summary one"),
            vec![
                answer_item("small-model", "answer A"),
                user_item(&question("B")),
                answer_item("small-model", "answer B"),
                user_item("C2"),
            ],
        ]
        .concat()
    );
}

#[tokio::test(flavor = "local")]
async fn a_pass_after_an_edit_summarizes_only_the_history_the_edit_kept() {
    let first = format!("A {}", "q".repeat(3_200));
    let provider = ScriptedRuntime::new([
        answer("answer A"),
        answer("answer B"),
        answer("answer C"),
        answer("summary of A"),
        answer("replaced B"),
    ]);
    let store = MemoryTreeStore::new();
    let written = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    written
        .send(text(&first), turn("A"))
        .unwrap()
        .await
        .unwrap();
    for name in ["B", "C"] {
        written.send(text(name), turn(name)).unwrap().await.unwrap();
    }
    let session = restore_compacting(&store, &provider).await;

    session
        .edit_and_send(edit_of(&session, "B", "op1", "B2").await)
        .await
        .unwrap();
    session.settled().await;

    // What the edit kept is over the threshold: the pass asks with the
    // replacement's request and summarizes what the request of A carried,
    // and no request holds an answer the edit removed.
    let requests = provider.requests();
    let [summary, replacement] = &requests[3..] else {
        panic!("{requests:?}");
    };
    assert_eq!(
        summary.items.as_ref(),
        [
            user_item(&first),
            answer_item("small-model", "answer A"),
            instructed_item("B2"),
        ]
    );
    assert_eq!(
        replacement.items.as_ref(),
        [
            boundary_items(&[(0, within_words(0, &first))], "summary of A"),
            vec![answer_item("small-model", "answer A"), user_item("B2")],
        ]
        .concat()
    );
}

/// A round that calls `shoot`.
fn shot_round(call: &str) -> Turn {
    Turn::Events(vec![
        event::tool_call(call, "shoot", json!({})),
        event::response(1, 1),
    ])
}

/// A tool whose result is the screenshot `png`.
fn shoot(png: B64Bytes) -> (String, Invoke) {
    tool("shoot", move |_| {
        let image = ResultPart::Image(MediaBytes {
            data: png.clone(),
            media_type: "image/png".into(),
        });
        Box::pin(async move {
            Ok(ToolOutcome {
                output: vec![image],
                ..output("")
            })
        })
    })
}

/// A vendor that takes `images` images or `body_bytes` bytes a request.
fn taking(images: Option<u32>, body_bytes: Option<u64>) -> RequestLimits {
    RequestLimits {
        body_bytes,
        images,
        audio: None,
        messages: jush_provider_common::MediaKinds::ALL,
        tool_results: jush_provider_common::MediaKinds::ALL,
        webp: false,
        tool_result_bytes: None,
    }
}

/// Whether `blocks` hold a compaction.
fn compacted(blocks: &[Block]) -> bool {
    blocks
        .iter()
        .any(|block| matches!(block, Block::CompactionBoundary(_) | Block::CompactionMarker(_)))
}

/// A session on `limits` whose model reads PNG, after four rounds that
/// each returned `shot` and an answer. The summary a pass would ask for is
/// scripted after them, so that one shows as a request rather than a wait.
async fn after_four_shots(
    shot: &B64Bytes,
    limits: Option<RequestLimits>,
) -> (AgentSession, ScriptedRuntime) {
    let rounds = [
        shot_round("shot-1"),
        shot_round("shot-2"),
        shot_round("shot-3"),
        shot_round("shot-4"),
        answer("four shots"),
        answer("summary of the shots"),
    ];
    let provider = match limits {
        Some(limits) => ScriptedRuntime::new(rounds).with_limits(limits),
        None => ScriptedRuntime::new(rounds),
    };
    let store = MemoryTreeStore::new();
    let tools = vec![shoot(shot.clone())];
    let session = start(&provider, tools, &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "model-a", &[FileExtension::Png])),
            runtime: None,
        })
        .unwrap();
    session
        .send(text("watch the screen"), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    (session, provider)
}

// Four sessions of a few scripted requests each: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn screenshots_near_a_vendors_image_or_byte_limit_never_compact_a_history_under_the_token_threshold() {
    let header = b"\x89PNG\r\n\x1a\n\0\0\0\x01".as_slice();
    // Four screenshots of 4,000 bytes of base64 each, a tenth of the window
    // in tokens. The vendor takes five images, or 20,000 bytes, a request,
    // so a request that carries four is at 80% of its limit.
    let shot = B64Bytes::from([header, &[0; 2_988]].concat());
    let cases = [
        ("images", taking(Some(5), None)),
        ("bytes", taking(None, Some(20_000))),
    ];
    for (limit, limits) in cases {
        // Compaction runs on tokens only: no summary request, no pass, and
        // the last request carries the four screenshots.
        let (session, provider) = after_four_shots(&shot, Some(limits)).await;
        let requests = provider.requests();
        assert_eq!(requests.len(), 5, "{limit}");
        let results = requests[4]
            .items
            .iter()
            .filter(|item| matches!(item, InferenceItem::ToolResult { .. }))
            .count();
        assert_eq!(results, 4, "{limit}");
        assert!(!compacted(&session.history().await.unwrap().blocks), "{limit}");

        // A switch to that vendor from one without limits does not compact
        // either, with the model before it or after.
        let (session, provider) = after_four_shots(&shot, None).await;
        let after = ScriptedRuntime::new([answer("after the switch")]).with_limits(limits);
        session
            .update_model(ModelSwitch {
                model: Box::new(model_reading("other", "model-b", &[FileExtension::Png])),
                runtime: Some(Box::new(after.clone())),
            })
            .unwrap();
        session
            .send(text("and now?"), turn("t2"))
            .unwrap()
            .await
            .unwrap();

        assert_eq!(provider.requests().len(), 5, "{limit}");
        assert_eq!(after.requests().len(), 1, "{limit}");
        assert!(!compacted(&session.history().await.unwrap().blocks), "{limit}");
    }
}

#[tokio::test(flavor = "local")]
async fn a_request_refused_for_its_size_is_not_compacted() {
    // An HTTP 413: the vendor's body or image limit, not the model's
    // window.
    let refused = Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "Request exceeds the maximum size".into(),
        code: ErrorCode::from_http(413, ""),
        diagnostics: None,
        retry_after: None,
    })]);
    // A summary and an answer after it stay unasked: no pass runs.
    let provider = ScriptedRuntime::new([
        answer("first"),
        refused,
        answer("summary of the first message"),
        answer("second"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session
        .send(text("one"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    let failed = session.send(text("two"), turn("t2")).unwrap().await;

    assert_eq!(
        failed.unwrap_err().code.as_deref(),
        Some("request_too_large")
    );
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(provider.remaining(), 2);
    assert!(!compacted(&session.history().await.unwrap().blocks));
}

// One session of five scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_summary_request_refused_for_its_size_fails_the_pass_without_a_smaller_window() {
    let refused = Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "Request exceeds the maximum size".into(),
        code: ErrorCode::from_http(413, ""),
        diagnostics: None,
        retry_after: None,
    })]);
    let provider = ScriptedRuntime::new([
        answer("one"),
        answer("two"),
        answer("three"),
        refused,
        // A summary of a smaller window stays unasked.
        answer("summary of the first half"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    for name in ["A", "B", "C"] {
        session.send(text(name), turn(name)).unwrap().await.unwrap();
    }

    let failed = session.compact().unwrap().await;

    assert_eq!(
        failed.unwrap_err().code.as_deref(),
        Some("request_too_large")
    );
    assert_eq!(summary_sizes(&provider).len(), 1);
    assert_eq!(provider.remaining(), 1);
    assert!(!compacted(&session.history().await.unwrap().blocks));
}

// One session and four scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_summary_request_gives_the_claude_code_cli_its_instruction_inside_the_message_the_cli_recorded()
 {
    // The CLI recorded the second message, after the metadata it writes
    // before one, before the vendor refused its request; the pass after the
    // refusal asks with that message last.
    let date = json!({
        "type": "attachment",
        "uuid": "recorded-date",
        "attachment": { "type": "date_change", "newDate": "2026-10-14" },
    });
    let meta = json!({
        "type": "user",
        "uuid": "recorded-meta",
        "isMeta": true,
        "message": { "role": "user", "content": "<model-switch>small-model</model-switch>" },
    });
    let recorded = json!({
        "type": "user",
        "uuid": "recorded-two",
        "message": { "role": "user", "content": [{ "type": "text", "text": "two" }] },
    });
    let provider = ScriptedRuntime::new([
        answer("first"),
        Turn::Events(vec![
            ProviderEvent::Entries {
                of: EntriesOf::Item(2),
                entries: [&date, &meta, &recorded]
                    .map(|value| Entry::new("claude-code:", value).expect("a JSON value serializes"))
                    .to_vec(),
            },
            ProviderEvent::Error(ProviderFailure {
                message: "prompt is too long".into(),
                code: Some(ErrorCode::ContextLengthExceeded),
                diagnostics: None,
                retry_after: None,
            }),
        ]),
        answer("summary of the first message"),
        answer("second"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session.send(text("one"), turn("t1")).unwrap().await.unwrap();

    session.send(text("two"), turn("t2")).unwrap().await.unwrap();

    // The session file a new CLI process resumes ends with the metadata as
    // the CLI wrote it, then one message, the recorded second with the
    // instruction as one more text block: two messages in a row would make
    // the CLI add a line break to the first one's text.
    let requests = provider.requests();
    let summary = &requests[2];
    assert!(is_copy(summary));
    let file = jush_provider_claude_code::testing::session(summary, "2026-10-14T12:00:00.000Z");
    let entries: Vec<serde_json::Value> = String::from_utf8(file)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let [.., written_date, written_meta, last] = entries.as_slice() else {
        panic!("{entries:#?}");
    };
    for (written, recorded) in [(written_date, &date), (written_meta, &meta)] {
        assert_eq!(written["uuid"], recorded["uuid"]);
        assert_eq!(written["attachment"], recorded["attachment"]);
        assert_eq!(written["message"], recorded["message"]);
    }
    assert_eq!(last["uuid"], "recorded-two");
    assert_eq!(
        last["message"]["content"],
        json!([
            { "type": "text", "text": "two" },
            { "type": "text", "text": COMPACTION_SUMMARY_INSTRUCTION },
        ])
    );
}

#[tokio::test(flavor = "local")]
async fn a_request_refused_for_its_tokens_compacts_and_goes_again_while_it_is_refused() {
    let provider = ScriptedRuntime::new([
        answer("first"),
        too_long(),
        answer("summary of the first message"),
        answer("second"),
        too_long(),
        answer("summary of the second message"),
        too_long(),
        answer("summary of the second answer"),
        answer("third"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    let retries = Rc::new(Cell::new(0));
    let _listener = session.subscribe({
        let retries = retries.clone();
        move |event| {
            if let SessionEvent::RetryScheduled { .. } = event {
                retries.set(retries.get() + 1);
            }
        }
    });
    session
        .send(text("one"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    session
        .send(text("two"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    // The refused request left nothing behind; the pass asked with it and
    // the instruction joined to its message, summarized what the first
    // request carried, and the request went again from the summary.
    let requests = provider.requests();
    let [first, refused, summary, again] = &requests[..4] else {
        panic!("{requests:?}");
    };
    assert_eq!(
        summary.items.as_ref(),
        [
            first.items.to_vec(),
            vec![
                answer_item("small-model", "first"),
                instructed_item("two")
            ]
        ]
        .concat()
    );
    assert_eq!(
        refused.items.as_ref(),
        [
            user_item("one"),
            answer_item("small-model", "first"),
            user_item("two")
        ]
    );
    assert_eq!(
        again.items.as_ref(),
        [
            boundary_items(&[(0, "one")], "summary of the first message"),
            vec![answer_item("small-model", "first"), user_item("two")],
        ]
        .concat()
    );
    assert_eq!(retries.get(), 0);
    assert!(!kinds(&session.history().await.unwrap().blocks).contains(&"error".to_owned()));

    // Refused again after its pass, the request goes again after another
    // pass, which summarizes the answer the first one left after its
    // boundary.
    session
        .send(text("three"), turn("t3"))
        .unwrap()
        .await
        .unwrap();

    assert_eq!(provider.remaining(), 0);
    let requests = provider.requests();
    let [.., refused_again, second_pass, last] = &requests[..] else {
        panic!("{requests:?}");
    };
    assert_eq!(requests.len(), 9, "{requests:?}");
    assert!(
        refused_again
            .items
            .contains(&answer_item("small-model", "second"))
    );
    assert_eq!(second_pass.items.last(), Some(&instructed_item("three")));
    assert!(!last.items.contains(&answer_item("small-model", "second")));
    assert_eq!(last.items.last(), Some(&user_item("three")));
    assert_eq!(retries.get(), 0);
    assert!(!kinds(&session.history().await.unwrap().blocks).contains(&"error".to_owned()));
}

/// A round that calls `work` and reports `input_tokens` of usage.
fn work_round(call: &str, input_tokens: u64) -> Turn {
    Turn::Events(vec![
        event::tool_call(call, "work", json!({})),
        event::response(input_tokens, 0),
    ])
}

// Four sessions of four scripted requests each: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn each_models_token_threshold_leaves_room_for_its_answer_and_the_summary_request() {
    for (window, output_limit, threshold) in [
        (1_000_000, 128_000, 967_000),
        (200_000, 64_000, 167_000),
        (128_000, 8_000, 107_000),
        // Half the window: room for the answer and the summary request
        // would leave less.
        (32_000, 32_000, 16_000),
    ] {
        // A usage one token under the threshold goes on; one at it compacts
        // after the round's tool.
        let provider = ScriptedRuntime::new([
            work_round("c1", threshold - 1),
            work_round("c2", threshold),
            answer("summary"),
            answer("done"),
        ]);
        let store = MemoryTreeStore::new();
        let work = tool("work", |_| Box::pin(async { Ok(output("worked")) }));
        let session = start(&provider, vec![work], &store, SessionConfig::default()).await;
        let mut model = model_of("stub", "sized-model");
        model.model.context_window = window;
        model.model.output_limit = Some(output_limit);
        session
            .update_model(ModelSwitch {
                model: Box::new(model),
                runtime: None,
            })
            .unwrap();

        session.send(text("go"), turn("t1")).unwrap().await.unwrap();

        let copies: Vec<bool> = provider.requests().iter().map(is_copy).collect();
        assert_eq!(copies, [false, false, true, false], "{window}: {threshold}");
    }
}

/// A turn of five calls in a 1,000-token window, each returning `output`;
/// the fifth round's usage reaches the threshold, so a pass follows its
/// call. Returns the session's requests.
async fn five_calls(output_text: String) -> Vec<jush_provider_common::InferenceRequest> {
    let provider = ScriptedRuntime::new([
        work_round("c1", 0),
        work_round("c2", 0),
        work_round("c3", 0),
        work_round("c4", 0),
        work_round("c5", 600),
        answer("summary of the first calls"),
        answer("done"),
    ]);
    let store = MemoryTreeStore::new();
    let work = tool("work", move |_| {
        let text = output_text.clone();
        Box::pin(async move { Ok(output(&text)) })
    });
    let session = small_session(&provider, vec![work], &store).await;
    session.send(text("go"), turn("t1")).unwrap().await.unwrap();
    assert_eq!(
        kinds(&session.history().await.unwrap().blocks)
            .iter()
            .filter(|kind| *kind == "compaction_boundary")
            .count(),
        1
    );
    provider.requests()
}

// Two sessions of seven scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn the_cut_keeps_the_recent_work_at_the_end_of_an_answered_request() {
    // Each call and its result weigh about 80 estimated tokens, so the last two
    // leave the 150 a 1,000-token window keeps: the window ends where the
    // request that carried the third call's result ended, and the fourth and
    // fifth calls stay as they were, each with its result.
    //
    // The summary request is the fifth request, the fifth call and its result,
    // then the instruction.
    let requests = five_calls("o".repeat(240)).await;
    let (fifth, summary, continuation) = (&requests[4], &requests[5], &requests[6]);
    let (sent, after) = summary.items.split_at(fifth.items.len());
    assert_eq!(sent, fifth.items.as_ref());
    assert_eq!(item_kinds(after), ["tool_use", "tool_result", "user_message"]);
    assert_eq!(after.last(), Some(&user_item(COMPACTION_SUMMARY_INSTRUCTION)));
    assert_eq!(
        item_kinds(&continuation.items),
        [
            "user_message",
            "user_message",
            "user_message",
            "tool_use",
            "tool_result",
            "tool_use",
            "tool_result",
            "user_message"
        ]
    );
    assert_eq!(
        continuation.items[..3],
        boundary_items(&[(0, "go")], "summary of the first calls")
    );

    // When no end leaves that much, the window ends where the latest
    // answered request's content ended: only the fifth call stays.
    let requests = five_calls("ok".to_owned()).await;
    let (fifth, summary, continuation) = (&requests[4], &requests[5], &requests[6]);
    assert_eq!(summary.items[..fifth.items.len()], fifth.items[..]);
    assert_eq!(
        item_kinds(&continuation.items[3..]),
        ["tool_use", "tool_result", "user_message"]
    );
}

/// The messages a boundary kept, each its index and its text.
fn kept_of(boundary: &Block) -> Vec<(u64, String)> {
    let Block::CompactionBoundary(boundary) = boundary else {
        panic!("not a boundary: {boundary:?}");
    };
    boundary.kept.iter().map(|kept| (kept.index, kept.text.clone())).collect()
}

/// The index of the user's message or steer of `blocks` whose text starts
/// with `start`.
fn message_at(blocks: &[Block], start: &str) -> u64 {
    let index = blocks
        .iter()
        .position(|block| {
            let content = match block {
                Block::User(user) => &user.content,
                Block::Steer(steer) => &steer.content,
                _ => return false,
            };
            matches!(content.first(), Some(UserContentBlock::Text { text }) if text.starts_with(start))
        })
        .unwrap_or_else(|| panic!("no message starts with {start:?}"));
    u64::try_from(index).unwrap()
}

// One session, two passes and messages of about 200 KB: a few
// milliseconds.
#[tokio::test(flavor = "local")]
async fn a_pass_keeps_the_users_newest_words_within_their_budget_beside_its_summary() {
    let (slow, releases, started) = gated_tool("slow");
    let provider = ScriptedRuntime::new([
        answer("noted"),
        answer("seen"),
        Turn::Events(vec![
            event::tool_call("call-1", "slow", json!({})),
            event::response(0, 0),
        ]),
        answer("done"),
        // A long report of 16,000 tokens in as many characters, which the
        // replay bound keeps whole, and the window keeps after its cut.
        answer(&"😀".repeat(16_000)),
        answer("summary one"),
        answer("going on"),
        answer("summary two"),
    ]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig {
        compaction: only_when_asked(),
        ..SessionConfig::default()
    };
    let session = start(&provider, vec![slow], &store, config).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "model-a", &[FileExtension::Png])),
            runtime: None,
        })
        .unwrap();
    let photo = png(4, 3, 1);
    let mut held = HeldMedia::default();
    held.hold(BlobRef::of(&photo), photo.clone());
    session.hold_media(held);
    let screenshot = || UserContentBlock::Image {
        source: MediaSource::Ref {
            r#ref: BlobRef::of(&photo),
            media_type: "image/png".into(),
            width: None,
            height: None,
        },
    };
    // 12,000 tokens and a screenshot; then 9,000 tokens; then a steer
    // with a screenshot of its own.
    let second = format!("Second s{}", "😀".repeat(11_998));
    let third = format!("Third {}", "あ".repeat(11_998));
    session.send(text("Keep the old rule."), turn("t1")).unwrap().await.unwrap();
    let mut with_image = text(&second);
    with_image.push(screenshot());
    session.send(with_image, turn("t2")).unwrap().await.unwrap();
    let running = session.send(text(&third), turn("t3")).unwrap();
    started.await.unwrap();
    let mut steer = text("Mind the tests.");
    steer.push(screenshot());
    session.steer(steer, BlockId::try_from("s1").unwrap()).unwrap();
    session
        .accept_agent_message(Notice::Message, agent_message("m1"))
        .await
        .unwrap();
    let _ = releases.borrow_mut().remove(0).send(());
    running.await.unwrap();
    session.send(text("Now report."), turn("t4")).unwrap().await.unwrap();

    session.compact().unwrap().await.unwrap();

    // Newest first:
    //
    // - The last message, the steer and the third message are kept whole,
    //   each named by its index, the steer's screenshot as `[Image]`.
    // - The second crosses the 10,000 tokens a 100,000-token window keeps, 10%
    //   of it, and keeps its text up to them, its index included.
    // - The first is left to the summary, and so is the agent's message.
    let blocks = session.history().await.unwrap().blocks;
    let at = |start: &str| message_at(&blocks, start);
    let (second_at, third_at, steer_at, last_at) = (at("Second s"), at("Third "), at("Mind the tests."), at("Now report."));
    // What the model reads of a kept message, in estimated tokens.
    let read = |index: u64, text: &str| format!("[#{index}]\n{text}").len().div_ceil(4);
    let whole = [
        (third_at, third.clone()),
        (steer_at, "Mind the tests. [Image]".to_owned()),
        (last_at, "Now report.".to_owned()),
    ];
    let left = 10_000 - whole.iter().map(|(index, text)| read(*index, text)).sum::<usize>();
    let up_to = |left: usize| {
        let room = left * 4 - format!("[#{second_at}]\n").len();
        second[..second.floor_char_boundary(room)].to_owned()
    };
    let boundary = blocks
        .iter()
        .find(|block| matches!(block, Block::CompactionBoundary(_)))
        .expect("the pass inserted a boundary");
    let first_kept: Vec<(u64, String)> = std::iter::once((second_at, up_to(left))).chain(whole.clone()).collect();
    assert_eq!(kept_of(boundary), first_kept);
    session.send(text("Go on."), turn("t5")).unwrap().await.unwrap();
    let requests = provider.requests();
    let next = requests.last().unwrap();
    // The next request carries the note, each kept message oldest first as
    // a user message of its index and its text, then the summary; no
    // screenshot's bytes.
    let kept_items: Vec<InferenceItem> = first_kept
        .iter()
        .map(|(index, text)| user_item(&format!("[#{index}]\n{text}")))
        .collect();
    assert_eq!(next.items[0], user_item(COMPACTION_NOTE));
    assert_eq!(next.items[1..5], kept_items[..]);
    assert_eq!(next.items[5], summary_item("summary one"));
    assert!(
        !next.items.iter().any(|item| matches!(item, InferenceItem::UserMessage { content }
            if content.iter().any(|part| matches!(part, UserPart::Image(_))))),
        "{:?}",
        next.items
    );

    // The next pass starts from what this boundary kept, each with the index
    // it had, and the new message pushes the edge further.
    session.compact().unwrap().await.unwrap();
    let blocks = session.history().await.unwrap().blocks;
    let go_on = message_at(&blocks, "Go on.");
    let boundary = blocks
        .iter()
        .rfind(|block| matches!(block, Block::CompactionBoundary(_)))
        .expect("the pass inserted a boundary");
    let left = left - read(go_on, "Go on.");
    let second_kept: Vec<(u64, String)> = std::iter::once((second_at, up_to(left)))
        .chain(whole)
        .chain([(go_on, "Go on.".to_owned())])
        .collect();
    assert_eq!(kept_of(boundary), second_kept);
    // Each index still names its message.
    let at = |start: &str| message_at(&blocks, start);
    assert_eq!(
        [at("Second s"), at("Third "), at("Mind the tests."), at("Now report.")],
        [second_at, third_at, steer_at, last_at]
    );
}

/// The position of the last `compaction_boundary` of `blocks`.
fn last_boundary(blocks: &[Block]) -> usize {
    blocks
        .iter()
        .rposition(|block| matches!(block, Block::CompactionBoundary(_)))
        .expect("the history was compacted")
}

// A few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_session_of_many_compactions_holds_only_its_last_window_and_reads_the_earlier_history_from_the_store() {
    let provider = ScriptedRuntime::new([
        answer("answer A"),
        answer("answer B"),
        answer("summary one"),
        answer("answer C"),
        answer("summary two"),
        answer("answer D"),
        answer("summary three"),
        answer("replaced A"),
    ]);
    let store = MemoryTreeStore::new();
    let written = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    for name in ["A", "B"] {
        written.send(text(&question(name)), turn(name)).unwrap().await.unwrap();
    }
    written.compact().unwrap().await.unwrap();
    written.send(text(&question("C")), turn("C")).unwrap().await.unwrap();
    written.compact().unwrap().await.unwrap();
    written.settled().await;
    written.dispose().await.unwrap();
    let path = store.path(&root());
    let window = last_boundary(&path);
    assert!(path[..window].iter().any(|block| matches!(block, Block::CompactionBoundary(_))));

    // Restored, it holds the blocks from the last boundary on, never the
    // ones before it.
    let (session, _) = restore_configured(
        store.checkpoint(&root()).unwrap(),
        &store,
        &provider,
        test_runtime(Vec::new()),
        Arc::new(FixedClock(Timestamp::UNIX_EPOCH)),
        SessionConfig {
            compaction: only_when_asked(),
            ..SessionConfig::default()
        },
    )
    .await;
    let held = session.transcript();
    assert_eq!((held.start, held.blocks), (window, path[window..].to_vec()));

    // A new compaction lets go of what came before it once its save
    // committed.
    session.send(text(&question("D")), turn("D")).unwrap().await.unwrap();
    session.compact().unwrap().await.unwrap();
    session.settled().await;
    let path = store.path(&root());
    let next = last_boundary(&path);
    assert!(next > window);
    let held = session.transcript();
    assert_eq!((held.start, held.blocks), (next, path[next..].to_vec()));

    // The earlier history is read from the store whole; the latest page is
    // the window's, and a page reads the rest when it shows it.
    assert_eq!(session.history().await.unwrap().blocks, path);
    let latest = session.latest_page(jush_conversation_lane_protocol::PAGE_BLOCKS);
    assert_eq!((latest.start, latest.length), (next, path.len()));

    // An edit of the first message, before every boundary, replaces the
    // history from it.
    session
        .edit_and_send(edit_of(&session, "A", "op1", "A2").await)
        .await
        .unwrap();
    session.settled().await;
    let path = store.path(&root());
    assert_eq!(kinds(&path), ["user", "text", "response"]);
    let held = session.transcript();
    assert_eq!((held.start, held.blocks), (0, path));
}

// A compaction inside a turn lets go of the request's first call, and the next
// call's list of the request still holds what it changed: the lists start at
// the request's own message, whose calls before the window are read from the
// store.
//
// One session, four scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_request_that_a_compaction_cut_lists_its_calls_from_its_own_message() {
    use jush_shared_types::EditKind;
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            event::tool_call(
                "call-1",
                "shell",
                json!({ "command": "1", "writes": [["/w/a.txt", "added", "", "one\n"]] }),
            ),
            event::response(1, 1),
        ]),
        Turn::Events(vec![
            event::tool_call("call-0", "shell", json!({ "command": "0" })),
            event::response(900, 0),
        ]),
        answer("summary one"),
        Turn::Events(vec![
            event::tool_call(
                "call-2",
                "shell",
                json!({ "command": "2", "writes": [["/w/b.txt", "modified", "x\n", "y\n"]] }),
            ),
            event::response(1, 1),
        ]),
        answer("Done."),
    ]);
    let store = MemoryTreeStore::new();
    let (_release, released) = oneshot::channel();
    let session = small_session(&provider, vec![shell_tool(released)], &store).await;
    session.send(text("Tidy up"), turn("t1")).unwrap().await.unwrap();

    let held = session.transcript();
    let first = held.blocks.iter().position(|block| matches!(block, Block::ToolCall(call) if call.tool_use_id == "call-1"));
    assert_eq!(first, None, "the window let go of the first call");
    let second = held
        .blocks
        .iter()
        .find(|block| matches!(block, Block::ToolCall(call) if call.tool_use_id == "call-2"))
        .unwrap();
    assert_eq!(
        listed(second, false),
        [("/w/a.txt".to_owned(), EditKind::Added), ("/w/b.txt".to_owned(), EditKind::Modified)]
    );
}

/// A shell tool whose input says what its command did: the files it wrote,
/// each `[path, kind, before, after]`, and the paths it removed. The call
/// whose input says `slow` returns once `release` fires.
fn shell_tool(release: oneshot::Receiver<()>) -> (String, Invoke) {
    let release = Rc::new(RefCell::new(Some(release)));
    tool("shell", move |call| {
        let input = &call.input;
        let files: Vec<EditedFile> = input["writes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|write| {
                let text = |at: usize| write[at].as_str().unwrap();
                let kind = if text(1) == "added" { EditKind::Added } else { EditKind::Modified };
                EditedFile {
                    path: text(0).into(),
                    kind,
                    from: None,
                    added: 1,
                    removed: 0,
                    outside: false,
                    edits: vec![EditSegment {
                        copies: Some(EditCopies {
                            original: BlobRef::of(text(2).as_bytes()),
                            modified: BlobRef::of(text(3).as_bytes()),
                        }),
                        binary: false,
                    }],
                }
            })
            .collect();
        let path_changes = input["removes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|path| PathChange::Removed {
                path: path.as_str().unwrap().into(),
            })
            .collect();
        let view = ToolView::Shell(ShellToolView {
            status: ShellViewStatus::Exited,
            command_id: CommandId::try_from(input["command"].as_str().unwrap()).unwrap(),
            exit_code: Some(0),
            lost_reason: None,
            running_ms: 1,
            idle_ms: 0,
            chunks: Vec::new(),
            view_truncated: false,
            files_truncated: (!files.is_empty()).then_some(false),
            files: (!files.is_empty()).then_some(files),
            path_changes,
            run_files: None,
            request_files: None,
        });
        let waits = if input["slow"] == true { release.borrow_mut().take() } else { None };
        Box::pin(async move {
            if let Some(waits) = waits {
                let _ = waits.await;
            }
            Ok(ToolOutcome {
                view: Some(view),
                ..output("exit code: 0")
            })
        })
    })
}

fn listed(block: &Block, run: bool) -> Vec<(String, EditKind)> {
    let Block::ToolCall(call) = block else {
        panic!("not a call: {block:?}");
    };
    let Some(ToolView::Shell(view)) = &call.view else {
        panic!("not a shell call: {block:?}");
    };
    let files = if run { &view.run_files } else { &view.request_files };
    files
        .iter()
        .flatten()
        .map(|file| (file.path.clone(), file.kind))
        .collect()
}

#[tokio::test(flavor = "local")]
async fn a_steer_sent_again_after_a_compaction_or_a_restore_runs_no_turn() {
    let (held, release) = gated_turn(vec![event::text("first"), event::response(0, 0)]);
    let provider = ScriptedRuntime::new([held, answer("read the steer"), answer("second"), answer("the summary")]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig { compaction: CompactionConfig::default(), ..SessionConfig::default() };
    let session = start(&provider, Vec::new(), &store, config).await;
    let running = session.send(long_message(), turn("t1")).unwrap();
    until(|| provider.requests().len() == 1).await;
    let steer = BlockId::try_from("s1").unwrap();
    session.steer(text("mind the tests"), steer.clone()).unwrap();
    let _ = release.send(());
    running.await.unwrap();
    session.settled().await;
    session.send(long_message(), turn("t2")).unwrap().await.unwrap();
    session.compact().unwrap().await.unwrap();
    session.settled().await;
    let requests = provider.requests().len();

    session.steer(text("mind the tests"), steer.clone()).unwrap();
    session.settled().await;
    assert_eq!(provider.requests().len(), requests);

    drop(session);
    let restored = restored(&store, &provider).await;
    restored.steer(text("mind the tests"), steer).unwrap();
    restored.settled().await;
    assert_eq!(provider.requests().len(), requests);
}

/// A valid 1 kHz mono 16-bit PCM WAV of `seconds` duration (~2 KB/s).
fn wav_pcm16(seconds: u32) -> B64Bytes {
    let pcm = jush_shared_types::audio::Pcm::new(1_000, 1, 16).unwrap();
    let payload_len = (seconds as usize) * 2_000;
    let header = pcm.wav_header(payload_len).unwrap();
    let mut bytes = Vec::with_capacity(header.len() + payload_len);
    bytes.extend_from_slice(&header);
    bytes.resize(header.len() + payload_len, 0);
    B64Bytes::from(bytes)
}

/// A round that emits signed reasoning and calls `listen`.
fn signed_listen_round(call: &str, thought: &str, sig: &str) -> Turn {
    Turn::Events(vec![
        ProviderEvent::ThinkingStart,
        ProviderEvent::ThinkingDelta(thought.into()),
        ProviderEvent::ThinkingSignature(sig.into()),
        event::tool_call(call, "listen", json!({})),
        event::response(1, 1),
    ])
}

/// A round that calls `listen`.
fn listen_round(call: &str) -> Turn {
    Turn::Events(vec![
        event::tool_call(call, "listen", json!({})),
        event::response(1, 1),
    ])
}

/// A tool whose result is a recording of `bytes` with `media_type`.
fn listen(bytes: B64Bytes, media_type: &'static str) -> (String, Invoke) {
    tool("listen", move |_| {
        let clip = ResultPart::Audio(MediaBytes {
            data: bytes.clone(),
            media_type: media_type.into(),
        });
        Box::pin(async move {
            Ok(ToolOutcome {
                output: vec![clip],
                ..output("")
            })
        })
    })
}

/// How many audio parts `request` carries across both user messages and tool results.
fn request_audio_count(request: &jush_provider_common::InferenceRequest) -> usize {
    request
        .items
        .iter()
        .map(|item| match item {
            InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
                content
                    .iter()
                    .filter(|part| matches!(part, UserPart::Audio(_)))
                    .count()
            }
            InferenceItem::ToolResult { output, .. } => output
                .iter()
                .filter(|part| matches!(part, ResultPart::Audio(_)))
                .count(),
            _ => 0,
        })
        .sum()
}

/// The signatures of all `AssistantThinking` items in `request`.
fn thinking_signatures(request: &jush_provider_common::InferenceRequest) -> Vec<&str> {
    request
        .items
        .iter()
        .filter_map(|item| match item {
            InferenceItem::AssistantThinking {
                signature: Some(sig),
                ..
            } => Some(sig.as_str()),
            _ => None,
        })
        .collect()
}

// One session of five scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn forward_epoch_audio_budget_evicts_earlier_audio_preserves_prefix_cache_and_retires_stale_reasoning()
 {
    let wav_4s = wav_pcm16(4);
    let limits = RequestLimits {
        audio: Some(AudioLimits {
            max_clip_seconds: 60,
            // 10 seconds at 24 kHz mono PCM16: fits two 4 s clips (8 s),
            // overflows on the third (12 s).
            max_combined_bytes: 24_000 * 2 * 10,
            sample_rate: 24_000,
        }),
        ..taking(None, None)
    };
    let provider = ScriptedRuntime::new([
        signed_listen_round("clip-1", "t1", "sig-1"),
        signed_listen_round("clip-2", "t2", "sig-2"),
        signed_listen_round("clip-3", "t3", "sig-3"),
        signed_listen_round("clip-4", "t4", "sig-4"),
        answer("finished all four clips"),
    ])
    .with_limits(limits);
    let store = MemoryTreeStore::new();
    let session = start(
        &provider,
        vec![listen(wav_4s, "audio/wav")],
        &store,
        SessionConfig::default(),
    )
    .await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "audio-model", &[FileExtension::Wav])),
            runtime: None,
        })
        .unwrap();

    session
        .send(text("review the four podcast clips"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    // Round 2 carries clip 1 (4 s); Round 3 carries clips 1 and 2 (8 s) with
    // an identical prefix to Round 2.
    assert_eq!(request_audio_count(&requests[1]), 1);
    assert_eq!(request_audio_count(&requests[2]), 2);
    assert_eq!(thinking_signatures(&requests[2]), vec!["sig-1", "sig-2"]);
    assert_eq!(&requests[2].items[..requests[1].items.len()], &requests[1].items[..]);

    // Round 4 (after clip 3 arrives -> 12 s > 10 s): proactively evicts clips 1
    // and 2 in one batch without failing or running summary compaction, keeps
    // only clip 3, and retires stale reasoning sig-2 and sig-3 (generated while
    // clips 1–2 were in context) while preserving pre-audio reasoning sig-1.
    assert_eq!(request_audio_count(&requests[3]), 1);
    assert_eq!(thinking_signatures(&requests[3]), vec!["sig-1"]);
    assert!(
        format!("{:?}", requests[3].items)
            .contains("omitted to fit the provider's combined audio limit"),
        "expected combined-limit omission notice: {:?}",
        requests[3].items
    );

    // Round 5 (after clip 4 arrives -> epoch 2 total 8 s <= 10 s): keeps clips
    // 3 and 4, keeps new-epoch reasoning sig-4, and matches Round 4's prefix
    // byte-for-byte so prompt caching and WebSocket continuations hit.
    assert_eq!(request_audio_count(&requests[4]), 2);
    assert_eq!(thinking_signatures(&requests[4]), vec!["sig-1", "sig-4"]);
    assert_eq!(&requests[4].items[..requests[3].items.len()], &requests[3].items[..]);
    assert!(!compacted(&session.history().await.unwrap().blocks));
}

// One session of three scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn over_limit_user_audio_degrades_on_replay_and_recovers_after_switching_to_unbounded_model() {
    let wav_15s = wav_pcm16(15);
    let wav_4s = wav_pcm16(4);
    let bounded = RequestLimits {
        audio: Some(AudioLimits {
            max_clip_seconds: 10,
            max_combined_bytes: 24_000 * 2 * 10,
            sample_rate: 24_000,
        }),
        ..taking(None, None)
    };
    let provider = ScriptedRuntime::new([
        answer("noted long clip"),
        answer("heard first two clips"),
    ])
    .with_limits(bounded);
    let store = MemoryTreeStore::new();
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "bounded-audio", &[FileExtension::Wav])),
            runtime: None,
        })
        .unwrap();

    let long_ref = BlobRef::of(&wav_15s);
    let short_ref = BlobRef::of(&wav_4s);
    let audio_part = |r#ref: &BlobRef| UserContentBlock::Audio {
        source: MediaSource::Ref {
            r#ref: r#ref.clone(),
            media_type: "audio/wav".into(),
            width: None,
            height: None,
        },
    };

    let mut held_long = HeldMedia::default();
    held_long.hold(long_ref.clone(), wav_15s);
    session.hold_media(held_long);

    // Single 15 s clip > 10 s limit degrades to text instead of breaking the turn.
    session
        .send(vec![audio_part(&long_ref)], turn("t1"))
        .unwrap()
        .await
        .unwrap();
    let requests = provider.requests();
    assert_eq!(request_audio_count(&requests[0]), 0);
    assert!(
        format!("{:?}", requests[0].items).contains("exceeds this model's 10 s audio limit"),
        "{:?}",
        requests[0].items
    );

    let mut held_short = HeldMedia::default();
    held_short.hold(short_ref.clone(), wav_4s);
    session.hold_media(held_short);

    // Single message with three 4 s clips (12 s > 10 s combined cap) keeps the
    // first two and degrades the third.
    session
        .send(
            vec![
                audio_part(&short_ref),
                audio_part(&short_ref),
                audio_part(&short_ref),
            ],
            turn("t2"),
        )
        .unwrap()
        .await
        .unwrap();
    let requests = provider.requests();
    assert_eq!(request_audio_count(&requests[1]), 2);
    assert!(
        format!("{:?}", requests[1].items)
            .contains("exceeds this model's combined audio limit for one request"),
        "{:?}",
        requests[1].items
    );

    // Switching to an unbounded model (such as Gemini) replays all four stored
    // clips natively because the transcript itself was never mutated.
    let unbounded = ScriptedRuntime::new([answer("heard all four")]).with_limits(taking(None, None));
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("other", "unbounded-audio", &[FileExtension::Wav])),
            runtime: Some(Box::new(unbounded.clone())),
        })
        .unwrap();
    session
        .send(text("now listen again"), turn("t3"))
        .unwrap()
        .await
        .unwrap();
    assert_eq!(request_audio_count(&unbounded.requests()[0]), 4);
}

// One session of six scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn reactive_audio_too_large_evicts_earlier_audio_and_retries_without_compacting() {
    let mp3 = B64Bytes::from(vec![0xFF; 64]);
    let combined_refusal = Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "The combined audio input is too large.".into(),
        code: ErrorCode::classify(
            Some("audio_too_large"),
            "The combined audio input is too large.",
        ),
        diagnostics: None,
        retry_after: None,
    })]);
    // No declared AudioLimits (simulates a provider with an undocumented lower
    // cap or a container-probe discrepancy).
    let provider = ScriptedRuntime::new([
        listen_round("clip-1"),
        listen_round("clip-2"),
        listen_round("clip-3"),
        combined_refusal,
        answer("heard clip 3"),
        answer("follow-up answer"),
    ])
    .with_limits(taking(None, None));
    let store = MemoryTreeStore::new();
    let session = start(
        &provider,
        vec![listen(mp3, "audio/mpeg")],
        &store,
        SessionConfig::default(),
    )
    .await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "audio-model", &[FileExtension::Mp3])),
            runtime: None,
        })
        .unwrap();

    session
        .send(text("review the podcast clips"), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    session
        .send(text("summarize what clip 3 said"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 6);
    // Request 4 carried all three clips and was refused.
    assert_eq!(request_audio_count(&requests[3]), 3);
    // Retry immediately evicted clips 1 and 2 without any summary compaction,
    // carrying only clip 3.
    assert!(!is_copy(&requests[4]));
    assert_eq!(request_audio_count(&requests[4]), 1);
    // Follow-up turn keeps the exact evicted prefix so prompt cache stays warm.
    assert_eq!(request_audio_count(&requests[5]), 1);
    assert_eq!(&requests[5].items[..requests[4].items.len()], &requests[4].items[..]);
    assert!(!compacted(&session.history().await.unwrap().blocks));
}

// One session of four scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn single_recording_audio_refusals_do_not_compact_and_invalid_audio_is_not_classified_as_size()
 {
    // Combined-audio refusals -> AudioTooLarge.
    for (code, message) in [
        (Some("audio_too_large"), "The combined audio input is too large."),
        (None, "Total audio duration exceeds maximum of 9.5 hours."),
    ] {
        assert_eq!(
            ErrorCode::classify(code, message),
            Some(ErrorCode::AudioTooLarge),
            "classify({code:?}, {message:?})"
        );
    }
    assert_eq!(
        ErrorCode::from_http(
            400,
            r#"OpenAI API request failed with HTTP 400: {"error":{"message":"The combined audio input is too large.","type":"invalid_request_error","param":"input","code":"audio_too_large"}}"#,
        ),
        Some(ErrorCode::AudioTooLarge)
    );

    // Single-recording size/duration refusals -> RequestTooLarge (never ContextLengthExceeded or AudioTooLarge).
    for (code, message) in [
        (Some("audio_too_large"), "The audio input is too long."),
        (Some("audio_too_large"), "The audio input is too large."),
        (
            Some("audio_too_large"),
            "Audio duration 1260.01 exceeds maximum duration of 1200.0.",
        ),
        (
            Some("audio_too_large"),
            "Audio must be less than 100.0 MB in size.",
        ),
        (Some("audio_too_large"), "Invalid recording."),
        (None, "The audio input is too long."),
        (
            None,
            "Audio duration 1260.01 exceeds maximum duration of 1200.0.",
        ),
    ] {
        assert_eq!(
            ErrorCode::classify(code, message),
            Some(ErrorCode::RequestTooLarge),
            "classify({code:?}, {message:?})"
        );
        let body = match code {
            Some(code) => format!(
                r#"OpenAI API request failed with HTTP 400: {{"error":{{"message":"{message}","code":"{code}"}}}}"#
            ),
            None => format!(
                r#"OpenAI API request failed with HTTP 400: {{"error":{{"message":"{message}"}}}}"#
            ),
        };
        assert_eq!(
            ErrorCode::from_http(400, &body),
            Some(ErrorCode::RequestTooLarge),
            "from_http(400, {body:?})"
        );
    }

    // Invalid/unsupported audio codes never become AudioTooLarge, RequestTooLarge, or ContextLengthExceeded.
    for code in [
        "invalid_audio",
        "invalid_audio_data",
        "invalid_audio_format",
        "invalid_audio_sample_rate",
        "unsupported_audio",
        "unsupported_audio_codec",
        "audio_too_short",
        "missing_audio_sample_rate",
    ] {
        for message in [
            "The combined audio input is too large.",
            "The audio parameter value is too long.",
        ] {
            assert_eq!(
                ErrorCode::classify(Some(code), message),
                Some(ErrorCode::Vendor(code.to_owned())),
                "classify({code}, {message})"
            );
            let body = format!(
                r#"OpenAI API request failed with HTTP 400: {{"error":{{"message":"{message}","code":"{code}"}}}}"#
            );
            assert_eq!(
                ErrorCode::from_http(400, &body),
                None,
                "from_http({code}, {message})"
            );
        }
    }

    // A single oversized clip fails fast without running compaction.
    let single_too_long = Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "The audio input is too long.".into(),
        code: ErrorCode::classify(Some("audio_too_large"), "The audio input is too long."),
        diagnostics: None,
        retry_after: None,
    })]);
    let provider = ScriptedRuntime::new([
        answer("first"),
        single_too_long,
        answer("unexpected summary"),
        answer("unexpected retry"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session
        .send(text("one"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    let failed = session.send(text("two"), turn("t2")).unwrap().await;
    assert_eq!(
        failed.unwrap_err().code.as_deref(),
        Some("request_too_large")
    );
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(provider.remaining(), 2);
    assert!(!compacted(&session.history().await.unwrap().blocks));
}

// One session of three scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn audio_recordings_weigh_by_duration_or_codec_class_and_unfixable_audio_refusal_unlocks_manual_compact()
 {
    // 1. Probed valid 5 s WAV weighs 5 * 20 = 100 tokens (+ media_type text).
    let wav_5s = wav_pcm16(5);
    let wav_blob = BlobRef::of(&wav_5s);
    let reading_wav = model_reading("stub", "audio-model", &[FileExtension::Wav]);
    let wav_block = Block::User(jush_shared_types::UserBlock {
        id: BlockId::try_from("u-wav").unwrap(),
        turn_id: turn("t1"),
        created_at: Timestamp::UNIX_EPOCH,
        request: None,
        model: reading_wav.clone(),
        content: vec![jush_shared_types::UserContentBlock::Audio {
            source: MediaSource::Ref {
                r#ref: wav_blob.clone(),
                media_type: "audio/wav".into(),
                width: None,
                height: None,
            },
        }],
        preamble: None,
        sent_by: None,
        assignment_id: None,
        labels: Labels::new(),
        comments: Vec::new(),
        entries: Vec::new(),
    });
    let mut held_wav = HeldMedia::default();
    held_wav.hold(wav_blob, wav_5s);
    let wav_view = ModelView::of(0, std::slice::from_ref(&wav_block), &held_wav).unwrap();
    let probed_tokens = block_tokens(
        &wav_block,
        &RequestView::new(&wav_view, &reading_wav.model, taking(None, None), &[]),
    );
    assert!(
        (100..=110).contains(&probed_tokens),
        "5 s WAV: got {probed_tokens}, expected ~100"
    );
    // When omitted by audio budget (max_clip_seconds = 3), it weighs only the
    // short placeholder text.
    let tight = RequestLimits {
        audio: Some(AudioLimits {
            max_clip_seconds: 3,
            max_combined_bytes: 24_000 * 2 * 60,
            sample_rate: 24_000,
        }),
        ..taking(None, None)
    };
    let omitted_tokens = block_tokens(
        &wav_block,
        &RequestView::new(&wav_view, &reading_wav.model, tight, &[]),
    );
    assert!(
        omitted_tokens < 40,
        "omitted 5 s WAV should weigh only placeholder text, got {omitted_tokens}"
    );

    // 2. Unprobed recordings fall back to codec compression class + floor.
    let cases = [
        ("audio/mpeg", FileExtension::Mp3, 750_000usize, 1_000u64),
        ("audio/flac", FileExtension::Flac, 2_500_000usize, 1_000u64),
        ("audio/wav", FileExtension::Wav, 4_000_000usize, 1_000u64),
        ("audio/mpeg", FileExtension::Mp3, 1_000usize, 300u64),
    ];
    for (media_type, ext, len, expected_media) in cases {
        let data = B64Bytes::from(vec![0u8; len]);
        let blob = BlobRef::of(&data);
        let reading = model_reading("stub", "audio-model", &[ext]);
        let block = Block::User(jush_shared_types::UserBlock {
            id: BlockId::try_from("u1").unwrap(),
            turn_id: turn("t1"),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: reading.clone(),
            content: vec![jush_shared_types::UserContentBlock::Audio {
                source: MediaSource::Ref {
                    r#ref: blob.clone(),
                    media_type: media_type.into(),
                    width: None,
                    height: None,
                },
            }],
            preamble: None,
            sent_by: None,
            assignment_id: None,
            labels: Labels::new(),
            comments: Vec::new(),
            entries: Vec::new(),
        });
        let mut held = HeldMedia::default();
        held.hold(blob, data);
        let view = ModelView::of(0, std::slice::from_ref(&block), &held).unwrap();
        let tokens = block_tokens(
            &block,
            &RequestView::new(&view, &reading.model, taking(None, None), &[]),
        );
        assert!(
            tokens >= expected_media && tokens <= expected_media + 10,
            "{media_type} ({len} B): got {tokens} tokens, expected ~{expected_media}"
        );
        let text_only = model_of("stub", "text-model");
        let text_only_tokens = block_tokens(
            &block,
            &RequestView::new(&view, &text_only.model, RequestLimits::default(), &[]),
        );
        assert!(
            text_only_tokens < 50,
            "{media_type} on text-only model: got {text_only_tokens}"
        );
    }

    // 3. When no earlier audio can be evicted, `audio_too_large` fails the turn
    // and unlocks manual `compact` below the normal 20% threshold.
    let combined_refusal = Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "The combined audio input is too large.".into(),
        code: Some(ErrorCode::AudioTooLarge),
        diagnostics: None,
        retry_after: None,
    })]);
    let provider = ScriptedRuntime::new([
        answer("first"),
        combined_refusal,
        answer("summary of first"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    session
        .send(text("one"), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    let failed = session.send(text("two"), turn("t2")).unwrap().await;
    assert_eq!(failed.unwrap_err().code.as_deref(), Some("audio_too_large"));
    session.compact().unwrap().await.unwrap();
    assert!(compacted(&session.history().await.unwrap().blocks));
}

/// Builds a valid MPEG-1 Layer III VBR stream with no Xing/VBRI header:
/// `fast_frames` at 320 kbps followed by `slow_frames` at 32 kbps (44.1 kHz,
/// 1,152 samples/frame). A seekable 16-frame estimate guesses far too short;
/// exact frame counting matches `(fast_frames + slow_frames) * 1152 / 44100`.
fn vbr_mp3_without_xing(fast_frames: usize, slow_frames: usize) -> B64Bytes {
    let mut out = Vec::with_capacity(fast_frames * 1044 + slow_frames * 104);
    for _ in 0..fast_frames {
        // MPEG-1 (11), Layer III (01), no CRC (1), 320 kbps (1110), 44.1 kHz (00), pad=0.
        out.extend_from_slice(&[0xFF, 0xFB, 0xE0, 0x00]);
        out.resize(out.len() + 1044 - 4, 0);
    }
    for _ in 0..slow_frames {
        // MPEG-1, Layer III, no CRC, 32 kbps (0001), 44.1 kHz (00), pad=0.
        out.extend_from_slice(&[0xFF, 0xFB, 0x10, 0x00]);
        out.resize(out.len() + 104 - 4, 0);
    }
    B64Bytes::from(out)
}

/// Builds a canonical 44-byte PCM16 WAV whose RIFF size omits the 4-byte `WAVE`
/// tag (short-RIFF writer quirk) so duration recovery is exercised.
fn short_riff_pcm16_wav(seconds: u32) -> B64Bytes {
    let mut wav = wav_pcm16(seconds).into_bytes().to_vec();
    let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
    wav[4..8].copy_from_slice(&(32u32 + data_len).to_le_bytes());
    B64Bytes::from(wav)
}

/// Builds a minimal ISO BMFF M4A header containing one `soun` track lasting
/// `seconds` (timescale 1,000).
fn minimal_m4a(seconds: u32) -> B64Bytes {
    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }
    let duration = seconds * 1_000;
    let mut ftyp = Vec::new();
    ftyp.extend_from_slice(b"M4A ");
    ftyp.extend_from_slice(&0u32.to_be_bytes());
    ftyp.extend_from_slice(b"isom");

    let mut mvhd = vec![0u8; 100];
    mvhd[12..16].copy_from_slice(&1_000u32.to_be_bytes());
    mvhd[16..20].copy_from_slice(&duration.to_be_bytes());
    mvhd[20..24].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    mvhd[24..26].copy_from_slice(&0x0100u16.to_be_bytes());
    mvhd[96..100].copy_from_slice(&2u32.to_be_bytes());

    let mut tkhd = vec![0u8; 84];
    tkhd[3] = 3; // track enabled + in movie
    tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
    tkhd[20..24].copy_from_slice(&duration.to_be_bytes());

    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&1_000u32.to_be_bytes());
    mdhd[16..20].copy_from_slice(&duration.to_be_bytes());

    let mut hdlr = vec![0u8; 25];
    hdlr[8..12].copy_from_slice(b"soun");

    let mut mdia = Vec::new();
    mdia.extend_from_slice(&mp4_box(b"mdhd", &mdhd));
    mdia.extend_from_slice(&mp4_box(b"hdlr", &hdlr));

    let mut trak = Vec::new();
    trak.extend_from_slice(&mp4_box(b"tkhd", &tkhd));
    trak.extend_from_slice(&mp4_box(b"mdia", &mdia));

    let mut moov = Vec::new();
    moov.extend_from_slice(&mp4_box(b"mvhd", &mvhd));
    moov.extend_from_slice(&mp4_box(b"trak", &trak));

    let mut out = Vec::new();
    out.extend_from_slice(&mp4_box(b"ftyp", &ftyp));
    out.extend_from_slice(&mp4_box(b"moov", &moov));
    B64Bytes::from(out)
}

#[test]
fn audio_duration_probes_vbr_mp3_short_riff_wav_m4a_and_isolates_cache_by_probe_kind() {
    // 1. VBR MP3 without Xing/VBRI: 16 frames @ 320 kbps + 200 frames @ 32 kbps.
    // Exact duration = 216 * 1152 / 44100 = 5.6424 s (seekable 16-frame guess
    // would wrongly estimate ~0.94 s).
    let vbr_mp3 = vbr_mp3_without_xing(16, 200).into_bytes();
    let expected_mp3 = (216.0 * 1152.0) / 44_100.0;
    let probed_mp3 = jush_shared_types::audio::duration_seconds("audio/mpeg", &vbr_mp3)
        .expect("VBR MP3 probes exact frame count");
    assert!(
        (probed_mp3 - expected_mp3).abs() < 0.05,
        "got {probed_mp3:.3} s, expected ~{expected_mp3:.3} s"
    );

    // 2. Minimal M4A audio track duration.
    let m4a = minimal_m4a(75).into_bytes();
    let probed_m4a = jush_shared_types::audio::duration_seconds("audio/mp4", &m4a)
        .expect("minimal M4A probes audio track duration");
    assert!(
        (probed_m4a - 75.0).abs() < 0.01,
        "got {probed_m4a:.3} s, expected 75.0 s"
    );

    // 3. Short-RIFF PCM16 WAV recovery + `(BlobRef, ProbeKind)` cache isolation:
    // probing the same blob under `audio/mp4` caches `None` for Mp4, which must
    // never poison a subsequent `audio/wav` probe of the same `BlobRef`.
    let short_wav = short_riff_pcm16_wav(10);
    let wav_blob = BlobRef::of(&short_wav);
    let short_wav_bytes = short_wav.into_bytes();
    assert_eq!(
        jush_shared_types::audio::cached_duration_seconds(&wav_blob, "audio/mp4", &short_wav_bytes),
        None
    );
    let recovered = jush_shared_types::audio::cached_duration_seconds(
        &wav_blob,
        "audio/wav",
        &short_wav_bytes,
    )
    .expect("short-RIFF WAV recovers duration despite prior Mp4 miss on same blob");
    assert!(
        (recovered - 10.0).abs() < 0.01,
        "got {recovered:.3} s, expected 10.0 s"
    );
}

// One session of five scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn retry_after_reactive_audio_eviction_restores_users_original_clip() {
    let clip_a = wav_pcm16(3);
    let clip_b = wav_pcm16(4);
    let combined_refusal = Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "The combined audio input is too large.".into(),
        code: Some(ErrorCode::AudioTooLarge),
        diagnostics: None,
        retry_after: None,
    })]);
    let provider = ScriptedRuntime::new([
        listen_round("clip-b"),
        combined_refusal,
        answer("heard only clip B after eviction"),
        answer("heard clip A again after retry"),
    ])
    .with_limits(taking(None, None));
    let blobs = MemoryBlobs::new();
    let store = MemoryTreeStore::with_blobs(blobs.clone());
    let session = start(
        &provider,
        vec![listen(clip_b, "audio/wav")],
        &store,
        SessionConfig::default(),
    )
    .await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "audio-model", &[FileExtension::Wav])),
            runtime: None,
        })
        .unwrap();
    let blob_a = blobs.put(clip_a).await.unwrap();

    session
        .send(
            vec![
                UserContentBlock::Text {
                    text: "listen to clip A".into(),
                },
                UserContentBlock::Audio {
                    source: MediaSource::Ref {
                        r#ref: blob_a,
                        media_type: "audio/wav".into(),
                        width: None,
                        height: None,
                    },
                },
            ],
            turn("t1"),
        )
        .unwrap()
        .await
        .unwrap();

    // Request 1 carried [A], called tool B. Request 2 carried [A, B] and was
    // refused; reactive eviction set omit_before = ToolCall B and Request 3
    // carried only [B].
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(request_audio_count(&requests[0]), 1);
    assert_eq!(request_audio_count(&requests[1]), 2);
    assert_eq!(request_audio_count(&requests[2]), 1);

    // Retrying turn `t1` removes ToolCall B and resets `audio_eviction` so the
    // user's original clip A is replayed instead of silently omitted.
    session.retry().unwrap().await.unwrap();
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(request_audio_count(&requests[3]), 1);
}

// One session of two scripted requests plus direct estimate assertions: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn audio_eviction_and_completed_tool_audio_update_anchored_context_estimates() {
    let wav_6s = wav_pcm16(6);
    let mut limits = taking(None, None);
    limits.audio = Some(AudioLimits {
        max_clip_seconds: 1_200,
        max_combined_bytes: 48_000 * 10, // 10 s combined budget
        sample_rate: 24_000,
    });

    // 1. User clip 2 evicts user clip 1 across a high reported usage anchor:
    // `context_usage()` drops the stale 20_000-token anchor instead of adding
    // clip 2 onto usage that still counted evicted clip 1.
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![event::text("heard clip 1"), event::response(20_000, 10)]),
        expired_key(),
    ])
    .with_limits(limits);
    let blobs = MemoryBlobs::new();
    let store = MemoryTreeStore::with_blobs(blobs.clone());
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "audio-model", &[FileExtension::Wav])),
            runtime: None,
        })
        .unwrap();
    let blob_1 = blobs.put(wav_6s.clone()).await.unwrap();
    let blob_2 = blobs.put(wav_pcm16(7)).await.unwrap();
    let user_audio_msg = |label: &str, r#ref: BlobRef| {
        vec![
            UserContentBlock::Text { text: label.into() },
            UserContentBlock::Audio {
                source: MediaSource::Ref {
                    r#ref,
                    media_type: "audio/wav".into(),
                    width: None,
                    height: None,
                },
            },
        ]
    };
    session
        .send(user_audio_msg("clip one", blob_1.clone()), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    assert_eq!(session.context_usage().await.unwrap().tokens, 20_010);

    let failed = session
        .send(user_audio_msg("clip two", blob_2.clone()), turn("t2"))
        .unwrap()
        .await;
    assert!(failed.is_err());
    let usage = session.context_usage().await.unwrap();
    assert!(
        usage.tokens < 5_000 && usage.tokens >= 140,
        "stale 20k anchor must be dropped after epoch eviction, got {usage:?}"
    );

    // 2. Completed `ToolCall` audio before the latest `Response` contributes to
    // the anchored estimate (and invalidates a stale anchor when it triggers
    // epoch eviction of an earlier tool clip).
    let reading = model_reading("stub", "audio-model", &[FileExtension::Wav]);
    let listen_def = jush_provider_common::ToolDefinition {
        name: "listen".into(),
        description: "listen".into(),
        input_schema: serde_json::Map::new(),
    };
    let mut held = HeldMedia::default();
    held.hold(blob_1.clone(), wav_6s.clone());
    held.hold(blob_2.clone(), wav_pcm16(7));
    let tool_block = |id: &str, call_id: &str, r#ref: BlobRef| {
        Block::ToolCall(jush_shared_types::ToolCallBlock {
            id: BlockId::try_from(id).unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: reading.clone(),
            tool_use_id: call_id.into(),
            tool_name: "listen".into(),
            input: "{}".into(),
            status: jush_shared_types::ToolCallStatus::Completed,
            output: vec![jush_shared_types::ToolResultContentBlock::Audio {
                source: jush_shared_types::ToolMediaSource::Ref {
                    r#ref,
                    media_type: "audio/wav".into(),
                    width: None,
                    height: None,
                },
            }],
            view: None,
            writing_started_at: None,
            ended_at: None,
            run: None,
            entries: Vec::new(),
        })
    };
    let response_block = |id: &str, input_tokens: u64| {
        Block::Response(jush_shared_types::ResponseBlock {
            id: BlockId::try_from(id).unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: reading.clone(),
            usage: Some(TokenUsage {
                input_tokens,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            }),
            sent_at: Some(Timestamp::UNIX_EPOCH),
            first_sent_at: None,
            first_output_at: None,
        })
    };

    // Single newly completed tool clip (6 s = 120 tok) added to 510-token anchor.
    let single_tool_blocks = vec![
        tool_block("tc-1", "c1", blob_1.clone()),
        response_block("r-1", 500),
    ];
    let single_view = ModelView::of(0, &single_tool_blocks, &held).unwrap();
    let single_tokens = context_tokens(
        &RequestView::new(&single_view, &reading.model, limits, std::slice::from_ref(&listen_def)),
        "sys",
    );
    assert!(
        single_tokens >= 510 + 120,
        "unanswered tool audio must be added to anchor, got {single_tokens}"
    );

    // Second newly completed tool clip (7 s) evicts the first (6 s) across the
    // emitting `Response 2` (20_010 tokens): anchor is invalidated and dropped.
    let evicted_tool_blocks = vec![
        tool_block("tc-1", "c1", blob_1),
        response_block("r-1", 500),
        tool_block("tc-2", "c2", blob_2),
        response_block("r-2", 20_000),
    ];
    let evicted_view = ModelView::of(0, &evicted_tool_blocks, &held).unwrap();
    let evicted_tokens = context_tokens(
        &RequestView::new(&evicted_view, &reading.model, limits, std::slice::from_ref(&listen_def)),
        "sys",
    );
    assert!(
        evicted_tokens < 5_000 && evicted_tokens >= 140,
        "tool-triggered epoch eviction must invalidate emitting Response anchor, got {evicted_tokens}"
    );
}

// One session of two scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn standalone_oversized_unprobed_clip_does_not_evict_earlier_valid_audio_or_reasoning() {
    let mut limits = taking(None, None);
    limits.audio = Some(AudioLimits {
        max_clip_seconds: 1_200,
        max_combined_bytes: 48_000 * 10, // 10 s combined budget
        sample_rate: 24_000,
    });
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingDelta("thought on clip 1".into()),
            ProviderEvent::ThinkingSignature("sig-1".into()),
            event::text("heard clip 1"),
            event::response(100, 10),
        ]),
        answer("clip 1 still present"),
    ])
    .with_limits(limits);
    let blobs = MemoryBlobs::new();
    let store = MemoryTreeStore::with_blobs(blobs.clone());
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading(
                "stub",
                "audio-model",
                &[FileExtension::Wav, FileExtension::M4a],
            )),
            runtime: None,
        })
        .unwrap();

    // Valid 4 s WAV fits easily.
    let valid_blob = blobs.put(wav_pcm16(4)).await.unwrap();
    // Unprobed 96 KB M4A has compressed fallback = 12 s (> 10 s combined cap alone).
    let oversized_unprobed = blobs.put(B64Bytes::from(vec![0x55; 96_000])).await.unwrap();

    session
        .send(
            vec![
                UserContentBlock::Text {
                    text: "clip one".into(),
                },
                UserContentBlock::Audio {
                    source: MediaSource::Ref {
                        r#ref: valid_blob,
                        media_type: "audio/wav".into(),
                        width: None,
                        height: None,
                    },
                },
            ],
            turn("t1"),
        )
        .unwrap()
        .await
        .unwrap();
    session
        .send(
            vec![
                UserContentBlock::Text {
                    text: "oversized unprobed clip".into(),
                },
                UserContentBlock::Audio {
                    source: MediaSource::Ref {
                        r#ref: oversized_unprobed,
                        media_type: "audio/mp4".into(),
                        width: None,
                        height: None,
                    },
                },
            ],
            turn("t2"),
        )
        .unwrap()
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    // Clip 1 stays kept and sig-1 stays intact; only the standalone oversized
    // clip is omitted.
    assert_eq!(request_audio_count(&requests[1]), 1);
    assert_eq!(thinking_signatures(&requests[1]), vec!["sig-1"]);
    assert!(
        format!("{:?}", requests[1].items)
            .contains("exceeds this model's combined audio limit for one request"),
        "{:?}",
        requests[1].items
    );
}

// One session of five scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn reactive_audio_eviction_on_later_text_turn_retires_post_audio_reasoning_and_keeps_post_eviction_reasoning()
 {
    let combined_refusal = Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "The combined audio input is too large.".into(),
        code: Some(ErrorCode::AudioTooLarge),
        diagnostics: None,
        retry_after: None,
    })]);
    let signed_answer = |thought: &str, sig: &str, reply: &str| {
        Turn::Events(vec![
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingDelta(thought.into()),
            ProviderEvent::ThinkingSignature(sig.into()),
            event::text(reply),
            event::response(100, 10),
        ])
    };
    let provider = ScriptedRuntime::new([
        signed_answer("thought 1", "sig-1", "heard clip 1"),
        signed_answer("thought 2", "sig-2", "heard clip 2"),
        combined_refusal,
        signed_answer("thought 3", "sig-3", "summary after eviction"),
        answer("follow-up after eviction"),
    ])
    .with_limits(taking(None, None));
    let blobs = MemoryBlobs::new();
    let store = MemoryTreeStore::with_blobs(blobs.clone());
    let session = start(&provider, Vec::new(), &store, SessionConfig::default()).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(model_reading("stub", "audio-model", &[FileExtension::Wav])),
            runtime: None,
        })
        .unwrap();
    let blob_1 = blobs.put(wav_pcm16(3)).await.unwrap();
    let blob_2 = blobs.put(wav_pcm16(4)).await.unwrap();
    let msg = |label: &str, r#ref: BlobRef| {
        vec![
            UserContentBlock::Text { text: label.into() },
            UserContentBlock::Audio {
                source: MediaSource::Ref {
                    r#ref,
                    media_type: "audio/wav".into(),
                    width: None,
                    height: None,
                },
            },
        ]
    };

    session.send(msg("clip 1", blob_1), turn("t1")).unwrap().await.unwrap();
    session.send(msg("clip 2", blob_2), turn("t2")).unwrap().await.unwrap();
    // Text-only turn 3 hits reactive combined-audio refusal.
    session.send(text("summarize"), turn("t3")).unwrap().await.unwrap();
    // Follow-up text turn 4 runs after post-eviction reasoning `sig-3`.
    session.send(text("follow up"), turn("t4")).unwrap().await.unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    // Request 3 (index 2) carried both clips and both sig-1, sig-2 -> refused.
    assert_eq!(request_audio_count(&requests[2]), 2);
    assert_eq!(thinking_signatures(&requests[2]), vec!["sig-1", "sig-2"]);
    // Retry (index 3) evicted clip 1, kept clip 2, and retired BOTH sig-1 and
    // sig-2 (since sig-2 was generated against the pre-eviction [clip 1, clip 2]
    // prefix).
    assert_eq!(request_audio_count(&requests[3]), 1);
    assert!(thinking_signatures(&requests[3]).is_empty());
    // Follow-up (index 4) keeps post-eviction sig-3 while sig-1/sig-2 stay retired.
    assert_eq!(request_audio_count(&requests[4]), 1);
    assert_eq!(thinking_signatures(&requests[4]), vec!["sig-3"]);
}

#[test]
fn audio_eviction_preserves_search_opaque_blocks_and_undeclared_tool_audio_weighs_text_only() {
    let reading = model_reading("stub", "audio-model", &[FileExtension::Wav]);
    let wav_6s = wav_pcm16(6);
    let wav_7s = wav_pcm16(7);
    let wav_60s = wav_pcm16(60);
    let b1 = BlobRef::of(&wav_6s);
    let b2 = BlobRef::of(&wav_7s);
    let b60 = BlobRef::of(&wav_60s);
    let mut held = HeldMedia::default();
    held.hold(b1.clone(), wav_6s);
    held.hold(b2.clone(), wav_7s);
    held.hold(b60.clone(), wav_60s);

    let mut limits = taking(None, None);
    limits.audio = Some(AudioLimits {
        max_clip_seconds: 1_200,
        max_combined_bytes: 48_000 * 10, // 10 s combined budget
        sample_rate: 24_000,
    });

    let user_block = |id: &str, t: &str, r#ref: BlobRef| {
        Block::User(jush_shared_types::UserBlock {
            id: BlockId::try_from(id).unwrap(),
            turn_id: turn(t),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: reading.clone(),
            content: vec![jush_shared_types::UserContentBlock::Audio {
                source: MediaSource::Ref {
                    r#ref,
                    media_type: "audio/wav".into(),
                    width: None,
                    height: None,
                },
            }],
            preamble: None,
            sent_by: None,
            assignment_id: None,
            labels: Labels::new(),
            comments: Vec::new(),
            entries: Vec::new(),
        })
    };
    let opaque_block = |id: &str, view: jush_shared_types::OpaqueView, entries: Vec<Entry>| {
        Block::Opaque(jush_shared_types::OpaqueBlock {
            id: BlockId::try_from(id).unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: reading.clone(),
            call_id: None,
            status: jush_shared_types::OpaqueStatus::Completed,
            view,
            ended_at: None,
            run: None,
            entries,
        })
    };

    let reasoning_entry = Entry::new("openai", &json!({"type": "reasoning", "id": "rs_1"})).unwrap();
    let search_entry = Entry::new("openai", &json!({"type": "web_search_call", "id": "ws_1"})).unwrap();
    let mixed_reasoning = Entry::new("openai", &json!({"type": "reasoning", "id": "rs_2"})).unwrap();
    let mixed_search = Entry::new("openai", &json!({"type": "web_search_call", "id": "ws_2"})).unwrap();

    let blocks = vec![
        user_block("u-1", "t1", b1),
        opaque_block(
            "op-reason",
            jush_shared_types::OpaqueView::Reasoning,
            vec![reasoning_entry],
        ),
        opaque_block(
            "op-search",
            jush_shared_types::OpaqueView::Search {
                action: jush_shared_types::SearchAction::Web {
                    queries: vec!["podcast".into()],
                },
                sources: Vec::new(),
            },
            vec![search_entry],
        ),
        opaque_block(
            "op-mixed",
            jush_shared_types::OpaqueView::Other {
                vendor: "openai".into(),
                name: "mixed".into(),
            },
            vec![mixed_reasoning, mixed_search],
        ),
        user_block("u-2", "t2", b2),
    ];

    let view = ModelView::of(0, &blocks, &held).unwrap();
    let request = RequestView::new(&view, &reading.model, limits, &[]);
    let replayed = replay(&request);

    let opaque_entry_ids: Vec<String> = replayed
        .items
        .iter()
        .filter_map(|item| match item {
            jush_provider_common::InferenceItem::Opaque { entries, .. } => Some(entries),
            _ => None,
        })
        .flatten()
        .filter_map(|entry| {
            serde_json::from_str::<serde_json::Value>(entry.json())
                .ok()
                .and_then(|v| v.get("id").and_then(|id| id.as_str()).map(str::to_owned))
        })
        .collect();
    assert_eq!(opaque_entry_ids, vec!["ws_1", "ws_2"]);
    assert_eq!(block_tokens(&blocks[1], &request), 0);
    assert!(block_tokens(&blocks[2], &request) > 0);
    assert!(block_tokens(&blocks[3], &request) > 0);

    // Undeclared tool call containing 60 s WAV weighs only its text fallback
    // (< 50 tokens), whereas when declared it weighs >= 1,200 audio tokens.
    let tool_call = Block::ToolCall(jush_shared_types::ToolCallBlock {
        id: BlockId::try_from("tc-removed").unwrap(),
        created_at: Timestamp::UNIX_EPOCH,
        request: None,
        model: reading.clone(),
        tool_use_id: "call-1".into(),
        tool_name: "removed_tool".into(),
        input: "{}".into(),
        status: jush_shared_types::ToolCallStatus::Completed,
        output: vec![jush_shared_types::ToolResultContentBlock::Audio {
            source: jush_shared_types::ToolMediaSource::Ref {
                r#ref: b60,
                media_type: "audio/wav".into(),
                width: None,
                height: None,
            },
        }],
        view: None,
        writing_started_at: None,
        ended_at: None,
        run: None,
        entries: Vec::new(),
    });
    let tool_view = ModelView::of(0, std::slice::from_ref(&tool_call), &held).unwrap();
    let undeclared_tokens = block_tokens(
        &tool_call,
        &RequestView::new(&tool_view, &reading.model, taking(None, None), &[]),
    );
    assert!(
        undeclared_tokens < 50,
        "undeclared tool audio must weigh text only, got {undeclared_tokens}"
    );
    let declared_def = jush_provider_common::ToolDefinition {
        name: "removed_tool".into(),
        description: "removed".into(),
        input_schema: serde_json::Map::new(),
    };
    let declared_tokens = block_tokens(
        &tool_call,
        &RequestView::new(
            &tool_view,
            &reading.model,
            taking(None, None),
            std::slice::from_ref(&declared_def),
        ),
    );
    assert!(
        declared_tokens >= 1_200,
        "declared 60 s tool audio must weigh >= 1,200 tokens, got {declared_tokens}"
    );
}

fn responses_sig(tag: &str, encoded_len: usize) -> String {
    let payload = "A".repeat(encoded_len);
    format!(r#"{tag}{{"type":"reasoning","encrypted_content":"{payload}"}}"#)
}

// Pure in-memory transcript estimation checks: sub-millisecond.
#[test]
fn encrypted_reasoning_tokens_weighs_responses_payloads_and_ignores_other_providers() {
    // 3,800 base64 chars -> 2,850 decoded bytes -> 2,200 net bytes -> 550 tokens.
    let codex_sig = responses_sig("codex:", 3_800);
    assert_eq!(encrypted_reasoning_tokens(&codex_sig), 550);
    // Multi-colon provider tags (`compatible:<entry_id>:`) are parsed too.
    let compat_sig = responses_sig("compatible:custom-entry:", 3_800);
    assert_eq!(encrypted_reasoning_tokens(&compat_sig), 550);
    // Payloads smaller than the 650-byte envelope overhead weigh zero.
    assert_eq!(encrypted_reasoning_tokens(&responses_sig("codex:", 800)), 0);
    // Non-Responses cryptographic signatures have no encrypted_content weight.
    assert_eq!(
        encrypted_reasoning_tokens(&format!("anthropic:{}", "E".repeat(4_000))),
        0
    );
    assert_eq!(
        encrypted_reasoning_tokens(&format!("google:{}", "C".repeat(4_000))),
        0
    );

    let codex_model = model_of("codex", "gpt-test");
    let anthropic_model = model_of("anthropic", "claude-test");
    let thinking = |id: &str, text: &str, sig: &str| {
        Block::Thinking(jush_shared_types::ThinkingBlock {
            id: BlockId::try_from(id).unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: codex_model.clone(),
            text: text.to_owned(),
            signature: Some(sig.to_owned()),
            ended_at: None,
            run: None,
            text_length: None,
            entries: Vec::new(),
        })
    };
    let user = |id: &str, msg: &str| {
        Block::User(jush_shared_types::UserBlock {
            id: BlockId::try_from(id).unwrap(),
            turn_id: turn("t1"),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: codex_model.clone(),
            content: vec![jush_shared_types::UserContentBlock::Text {
                text: msg.to_owned(),
            }],
            preamble: None,
            sent_by: None,
            assignment_id: None,
            labels: Labels::new(),
            comments: Vec::new(),
            entries: Vec::new(),
        })
    };
    let response = |id: &str, input: u64, output: u64| {
        Block::Response(jush_shared_types::ResponseBlock {
            id: BlockId::try_from(id).unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: codex_model.clone(),
            usage: Some(TokenUsage {
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            }),
            sent_at: None,
            first_sent_at: None,
            first_output_at: None,
        })
    };

    let held = jush_agent_store::media::HeldMedia::default();
    let empty_thought = thinking("th-1", "", &codex_sig);
    let view = ModelView::of(0, std::slice::from_ref(&empty_thought), &held).unwrap();
    let same_provider =
        RequestView::new(&view, &codex_model.model, taking(None, None), &[]).with_provider("codex");
    assert_eq!(block_tokens(&empty_thought, &same_provider), 550);

    let other_provider = RequestView::new(&view, &anthropic_model.model, taking(None, None), &[])
        .with_provider("anthropic");
    assert_eq!(block_tokens(&empty_thought, &other_provider), 0);

    let retired = same_provider.with_retire_all_reasoning(true);
    assert_eq!(block_tokens(&empty_thought, &retired), 0);

    // Anchored context estimate: healthy encrypted reasoning (550) below
    // reported usage (1,000) does not double-count; a burst (3 x 550 = 1,650)
    // exceeds usage (1,000) and surfaces through max(anchored, encrypted).
    let healthy_blocks = vec![
        user("u-1", "hi"),
        thinking("th-h1", "", &codex_sig),
        response("r-1", 900, 100),
    ];
    let healthy_view = ModelView::of(0, &healthy_blocks, &held).unwrap();
    let healthy_req = RequestView::new(&healthy_view, &codex_model.model, taking(None, None), &[])
        .with_provider("codex");
    assert_eq!(context_tokens(&healthy_req, "sys"), 1_000);

    let burst_blocks = vec![
        user("u-1", "hi"),
        thinking("th-b1", "", &codex_sig),
        thinking("th-b2", "", &codex_sig),
        thinking("th-b3", "", &codex_sig),
        response("r-1", 900, 100),
    ];
    let burst_view = ModelView::of(0, &burst_blocks, &held).unwrap();
    let burst_req = RequestView::new(&burst_view, &codex_model.model, taking(None, None), &[])
        .with_provider("codex");
    assert_eq!(context_tokens(&burst_req, "sys"), 1_650);

    // Switching to another provider ignores foreign encrypted reasoning.
    let switched_req =
        RequestView::new(&burst_view, &anthropic_model.model, taking(None, None), &[])
            .with_provider("anthropic");
    assert_eq!(context_tokens(&switched_req, "sys"), 1_000);
}

// Pure in-memory compaction_window checks: sub-millisecond.
#[test]
fn compaction_window_bounds_kept_tail_past_oversized_responses() {
    let model = small_model();
    let sig = responses_sig("codex:", 3_800); // 550 tokens > 500 cap
    let held = jush_agent_store::media::HeldMedia::default();

    let user = |id: &str, msg: &str| {
        Block::User(jush_shared_types::UserBlock {
            id: BlockId::try_from(id).unwrap(),
            turn_id: turn(id),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: model.clone(),
            content: vec![jush_shared_types::UserContentBlock::Text {
                text: msg.to_owned(),
            }],
            preamble: None,
            sent_by: None,
            assignment_id: None,
            labels: Labels::new(),
            comments: Vec::new(),
            entries: Vec::new(),
        })
    };
    let thinking = |id: &str| {
        Block::Thinking(jush_shared_types::ThinkingBlock {
            id: BlockId::try_from(id).unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: model.clone(),
            text: String::new(),
            signature: Some(sig.clone()),
            ended_at: None,
            run: None,
            text_length: None,
            entries: Vec::new(),
        })
    };
    let text_block = |id: &str, msg: &str| {
        Block::Text(jush_shared_types::TextBlock {
            id: BlockId::try_from(id).unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: model.clone(),
            text: msg.to_owned(),
            ended_at: None,
            forkable: true,
            code_files: None,
            pictures: None,
            entries: Vec::new(),
        })
    };
    let resp = |id: &str| {
        Block::Response(jush_shared_types::ResponseBlock {
            id: BlockId::try_from(id).unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: model.clone(),
            usage: Some(TokenUsage {
                input_tokens: 100,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            }),
            sent_at: None,
            first_sent_at: None,
            first_output_at: None,
        })
    };

    // 1. Oversized latest response alone -> cuts after Response (blocks.len()).
    let blocks = vec![user("u1", "start"), thinking("th1"), text_block("a1", "ok"), resp("r1")];
    let view = ModelView::of(0, &blocks, &held).unwrap();
    let req = RequestView::new(&view, &model.model, taking(None, None), &[])
        .with_provider(&model.provider_id);
    let win = compaction_window(&req, &model, 150, Some(500));
    assert_eq!(win.cut, blocks.len());

    // 2. Oversized latest response + unanswered trailing User -> cuts before User.
    let mut with_user = blocks.clone();
    with_user.push(user("u2", "next step"));
    let view = ModelView::of(0, &with_user, &held).unwrap();
    let req = RequestView::new(&view, &model.model, taking(None, None), &[])
        .with_provider(&model.provider_id);
    let win = compaction_window(&req, &model, 150, Some(500));
    assert_eq!(win.cut, 4);

    // 3. Oversized earlier response followed by a tiny latest response -> cuts
    //    before the tiny latest response so the oversized response is summarized.
    let earlier_oversized = vec![
        user("u1", "start"),
        thinking("th1"),
        text_block("a1", "big"),
        resp("r1"),
        user("u2", "ping"),
        text_block("a2", "pong"),
        resp("r2"),
    ];
    let view = ModelView::of(0, &earlier_oversized, &held).unwrap();
    let req = RequestView::new(&view, &model.model, taking(None, None), &[])
        .with_provider(&model.provider_id);
    let win = compaction_window(&req, &model, 150, Some(500));
    assert_eq!(win.cut, 5, "must not step back over oversized earlier response");

    // 4. Tiny normal response + giant unanswered User (>= cap) -> does not cut
    //    past the tiny normal response.
    let huge_next = vec![
        user("u1", "start"),
        text_block("a1", "short"),
        resp("r1"),
        user("u2", &"x".repeat(3_000)),
    ];
    let view = ModelView::of(0, &huge_next, &held).unwrap();
    let req = RequestView::new(&view, &model.model, taking(None, None), &[])
        .with_provider(&model.provider_id);
    let win = compaction_window(&req, &model, 150, Some(500));
    assert_eq!(win.cut, 1);
}

// One session and five scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn encrypted_reasoning_burst_triggers_compaction_cuts_response_and_retries_summary_without_reasoning()
{
    let sig = responses_sig("codex:", 3_800); // 550 tokens per block
    let overloaded = || {
        Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
            message: "An error occurred while processing your request.".into(),
            code: Some(ErrorCode::Overloaded),
            diagnostics: None,
            retry_after: None,
        })])
    };
    let burst_turn = Turn::Events(vec![
        ProviderEvent::ThinkingStart,
        ProviderEvent::ThinkingSignature(sig.clone()),
        ProviderEvent::ThinkingStart,
        ProviderEvent::ThinkingSignature(sig),
        event::text("working"),
        // Reported usage (110) stays well below the 500-token threshold while
        // encrypted reasoning (1,100) exceeds it.
        event::response(100, 10),
    ]);
    let provider = ScriptedRuntime::new([
        burst_turn,
        // Compaction attempt 1 (cache-warm with signed reasoning) exhausts its
        // transient retries with deterministic overloaded: the first failure
        // is retried at once, and the second has spent its attempt's time
        // failing, past the nanosecond `max_failing` allows.
        overloaded(),
        overloaded(),
        // Compaction attempt 2 (fresh runtime without signed reasoning) succeeds.
        answer("clean summary without reasoning"),
        // Turn 2 proceeds on the compacted history.
        answer("all clear"),
    ]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig {
        retry: jush_agent_session::RetryPolicy {
            max_failing: std::time::Duration::from_nanos(1),
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::from_secs(1),
        },
        ..SessionConfig::default()
    };
    let session = start(&provider, Vec::new(), &store, config).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();
    session
        .send(text("start work"), turn("t1"))
        .unwrap()
        .await
        .unwrap();

    let usage = session.context_usage().await.unwrap();
    assert!(
        usage.tokens >= 1_100,
        "encrypted reasoning burst must surface in context usage, got {}",
        usage.tokens
    );

    session
        .send(text("continue"), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    assert_eq!(provider.remaining(), 0);
    // Attempt 1 borrowed the compaction runtime (`for_compaction`), while
    // attempt 2 created a fresh runtime (`fresh`) without incrementing clones.
    assert_eq!(provider.compaction_clones(), 1);

    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    let summary_with_reasoning = &requests[1];
    let summary_without_reasoning = &requests[3];
    let turn_two = &requests[4];

    assert!(
        summary_with_reasoning
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. })),
        "first summary attempt should stay cache-warm with signed reasoning"
    );
    assert!(
        !summary_without_reasoning
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. })),
        "retry summary attempt must omit signed reasoning"
    );
    assert!(
        !turn_two
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. })),
        "oversized Turn 1 response must be compacted away before Turn 2"
    );
    assert!(
        turn_two.items.iter().any(|item| matches!(
            item,
            InferenceItem::UserMessage { content }
                if content.iter().any(|part| matches!(part, UserPart::Text(t) if t.contains("clean summary without reasoning")))
        )),
        "Turn 2 must carry the summary boundary"
    );
    assert!(
        turn_two.items.iter().any(|item| matches!(
            item,
            InferenceItem::UserMessage { content }
                if content.iter().any(|part| matches!(part, UserPart::Text(t) if t == "continue"))
        )),
        "Turn 2 must preserve the unanswered user input after the boundary"
    );
}

// Two sessions and seven scripted requests total: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn in_turn_encrypted_reasoning_burst_compacts_before_tool_round_and_arrived_input() {
    let sig = responses_sig("codex:", 3_800); // 550 tokens > 500 threshold

    // Part A: tool round with low reported usage (110) but 550 encrypted tokens.
    let burst_call = Turn::Events(vec![
        ProviderEvent::ThinkingStart,
        ProviderEvent::ThinkingSignature(sig.clone()),
        event::tool_call("c1", "work", json!({})),
        event::response(100, 10),
    ]);
    let provider = ScriptedRuntime::new([
        burst_call,
        answer("summary after tool burst"),
        answer("finished after compaction"),
    ]);
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output("ok")) }));
    let session = small_session(&provider, vec![work], &store).await;
    session.send(text("run tool"), turn("t1")).unwrap().await.unwrap();

    assert_eq!(provider.remaining(), 0);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(is_copy(&requests[1]), "in-turn compaction must run after tool burst");
    assert!(
        !requests[2]
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. })),
        "continuation after in-turn compaction must drop the oversized reasoning"
    );

    // Part B: answered response (no tool call) with encrypted burst while a
    // steer arrives mid-stream so the turn continues.
    let (held, release) = gated_turn(vec![
        ProviderEvent::ThinkingStart,
        ProviderEvent::ThinkingSignature(sig),
        event::text("partial answer"),
        event::response(100, 10),
    ]);
    let provider = ScriptedRuntime::new([
        held,
        answer("summary before steer continuation"),
        answer("answered steer cleanly"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    let running = session.send(text("start"), turn("t1")).unwrap();
    until(|| provider.requests().len() == 1).await;
    session
        .steer(text("also check this"), BlockId::try_from("s-1").unwrap())
        .unwrap();
    let _ = release.send(());
    running.await.unwrap();

    assert_eq!(provider.remaining(), 0);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        is_copy(&requests[1]),
        "continuing turn via arrived input must compact before the next request"
    );
    assert!(
        !requests[2]
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. })),
        "continuation after steer compaction must not replay the oversized reasoning"
    );
}

// Two sessions and nine scripted requests total: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn compaction_summary_retire_reasoning_handles_request_too_large_and_context_length_exceeded()
{
    let sig = responses_sig("codex:", 3_800);
    let request_too_large = || {
        Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
            message: "Request exceeds maximum size".into(),
            code: Some(ErrorCode::RequestTooLarge),
            diagnostics: None,
            retry_after: None,
        })])
    };
    let signed_answer = |reply: &str| {
        Turn::Events(vec![
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingSignature(sig.clone()),
            event::text(reply),
            event::response(100, 10),
        ])
    };

    // 1. RequestTooLarge retries once without reasoning; a second
    //    RequestTooLarge fails immediately without shrinking the window.
    let provider = ScriptedRuntime::new([
        signed_answer("one"),
        signed_answer("two"),
        request_too_large(),
        request_too_large(),
        answer("should never be asked"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    session.send(text("A"), turn("t1")).unwrap().await.unwrap();
    session.send(text("B"), turn("t2")).unwrap().await.unwrap();

    let failed = session.compact().unwrap().await;
    assert_eq!(failed.unwrap_err().code.as_deref(), Some("request_too_large"));
    assert_eq!(summary_sizes(&provider).len(), 2);
    assert_eq!(provider.remaining(), 1);

    // 2. ContextLengthExceeded retires reasoning first, then falls through to
    //    window-only / halving while keeping reasoning retired.
    let provider = ScriptedRuntime::new([
        signed_answer("one"),
        signed_answer("two"),
        signed_answer("three"),
        too_long(), // attempt 1: whole + reasoning
        too_long(), // attempt 2: whole, no reasoning
        answer("half summary without reasoning"), // attempt 3: window/half, no reasoning
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session_with(&provider, Vec::new(), &store, only_when_asked()).await;
    session.send(text(&"a".repeat(600)), turn("t1")).unwrap().await.unwrap();
    session.send(text(&"b".repeat(600)), turn("t2")).unwrap().await.unwrap();
    session.send(text(&"c".repeat(600)), turn("t3")).unwrap().await.unwrap();

    session.compact().unwrap().await.unwrap();
    assert_eq!(provider.remaining(), 0);
    let summaries: Vec<_> = provider
        .requests()
        .into_iter()
        .filter(is_copy)
        .collect();
    assert_eq!(summaries.len(), 3);
    assert!(
        summaries[0]
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. }))
    );
    assert!(
        !summaries[1]
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. }))
    );
    assert!(
        !summaries[2]
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. }))
    );
    assert!(summaries[2].items.len() < summaries[1].items.len());
}

// Reproduces Finding 1: halving during preflight leaves an oversized response
// after the first boundary; preflight must keep compacting until below
// threshold so the next turn does not replay the offending reasoning.
#[tokio::test(flavor = "local")]
async fn preflight_runs_follow_up_pass_when_halving_leaves_oversized_reasoning() {
    let sig = responses_sig("codex:", 3_800); // 550 tokens > 500 threshold
    let provider = ScriptedRuntime::new([
        answer("first"),
        Turn::Events(vec![
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingSignature(sig.clone()),
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingSignature(sig),
            event::text("second"),
            event::response(100, 10),
        ]),
        // Pass 1: attempt 1 (whole + reasoning) -> too_long, attempt 2 (whole,
        // no reasoning) -> too_long, attempt 3 (window, no reasoning) ->
        // too_long, attempt 4 (halved window) -> succeeds, leaving the
        // oversized second response intact after the first boundary.
        too_long(),
        too_long(),
        too_long(),
        answer("summary of first half"),
        // Pass 2: summarizes the remaining oversized second response.
        answer("summary clearing oversized second response"),
        // Turn 3 proceeds without replaying any encrypted reasoning.
        answer("turn 3 ok"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    session
        .send(text(&"a".repeat(800)), turn("t1"))
        .unwrap()
        .await
        .unwrap();
    session
        .send(text(&"b".repeat(800)), turn("t2"))
        .unwrap()
        .await
        .unwrap();

    session
        .send(text("continue"), turn("t3"))
        .unwrap()
        .await
        .unwrap();

    assert_eq!(provider.remaining(), 0);
    let requests = provider.requests();
    let final_req = requests.last().unwrap();
    assert!(!is_copy(final_req));
    assert!(
        !final_req
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. })),
        "next normal request after halved preflight must not replay oversized reasoning"
    );
}

// Reproduces Finding 2: an interrupted oversized response without a closing
// Response (`[User, encrypted Thinking, visible Text, Error]`) must be
// compactable so Resume / Compact can recover instead of deadlocking.
#[tokio::test(flavor = "local")]
async fn interrupted_oversized_response_without_response_block_can_compact_and_resume() {
    let sig = responses_sig("codex:", 3_800); // 550 tokens > 500 threshold
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingSignature(sig.clone()),
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingSignature(sig),
            event::text("Partial visible progress before crash."),
            ProviderEvent::Error(ProviderFailure {
                message: "server_error".into(),
                code: Some(ErrorCode::Overloaded),
                diagnostics: None,
                retry_after: None,
            }),
        ]),
        // Compaction summary during Resume preflight (or manual Compact).
        answer("summary of interrupted work"),
        // Resumed turn continues cleanly without replaying the burst.
        answer("finished cleanly"),
    ]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig {
        retry: jush_agent_session::RetryPolicy {
            max_failing: std::time::Duration::ZERO,
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::from_secs(1),
        },
        ..SessionConfig::default()
    };
    let session = start(&provider, Vec::new(), &store, config).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();

    session
        .send(text("do task"), turn("t1"))
        .unwrap()
        .await
        .unwrap_err();

    session.resume(None).unwrap().await.unwrap();

    assert_eq!(provider.remaining(), 0);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(is_copy(&requests[1]), "preflight compaction must run on resume");
    assert!(
        !requests[2]
            .items
            .iter()
            .any(|item| matches!(item, InferenceItem::AssistantThinking { .. })),
        "resumed request must not replay the interrupted oversized reasoning"
    );
}

// Reproduces Finding 4: Overloaded with Retry-After exceeding policy max_delay
// must remain terminal and must not trigger an immediate fallback summary call.
#[tokio::test(flavor = "local")]
async fn compaction_fallback_respects_retry_after_exceeding_max_delay() {
    let sig = responses_sig("codex:", 3_800);
    let long_retry_after = Turn::Events(vec![ProviderEvent::Error(ProviderFailure {
        message: "Service unavailable".into(),
        code: Some(ErrorCode::Overloaded),
        diagnostics: None,
        retry_after: Some(std::time::Duration::from_secs(120)),
    })]);
    let provider = ScriptedRuntime::new([
        Turn::Events(vec![
            ProviderEvent::ThinkingStart,
            ProviderEvent::ThinkingSignature(sig),
            event::text("one"),
            event::response(100, 10),
        ]),
        long_retry_after,
        answer("must not immediately violate retry-after"),
    ]);
    let store = MemoryTreeStore::new();
    let config = SessionConfig {
        compaction: only_when_asked(),
        retry: jush_agent_session::RetryPolicy {
            max_failing: std::time::Duration::from_secs(60),
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::from_secs(30),
        },
        ..SessionConfig::default()
    };
    let session = start(&provider, Vec::new(), &store, config).await;
    session
        .update_model(ModelSwitch {
            model: Box::new(small_model()),
            runtime: None,
        })
        .unwrap();
    session.send(text("A"), turn("t1")).unwrap().await.unwrap();

    let failed = session.compact().unwrap().await;
    assert_eq!(failed.unwrap_err().code.as_deref(), Some("overloaded"));
    assert_eq!(
        summary_sizes(&provider).len(),
        1,
        "must not immediately send fallback summary when Retry-After exceeds max_delay"
    );
    assert_eq!(provider.remaining(), 1);
}

// Reproduces Finding 5: recalling the only steer while in-turn compaction runs
// after an answered response must end the turn without sending an extra request.
#[tokio::test(flavor = "local")]
async fn recalling_the_only_steer_during_compaction_ends_turn_without_extra_request() {
    let sig = responses_sig("codex:", 3_800);
    let (held_answer, release_answer) = gated_turn(vec![
        ProviderEvent::ThinkingStart,
        ProviderEvent::ThinkingSignature(sig),
        event::text("complete answer"),
        event::response(100, 10),
    ]);
    let (held_summary, release_summary) = gated_turn(vec![
        event::text("compacted summary"),
        event::response(0, 0),
    ]);
    let provider = ScriptedRuntime::new([
        held_answer,
        held_summary,
        answer("unexpected continuation after steer recall"),
    ]);
    let store = MemoryTreeStore::new();
    let session = small_session(&provider, Vec::new(), &store).await;
    let running = session.send(text("start"), turn("t1")).unwrap();
    until(|| provider.requests().len() == 1).await;

    let steer_id = BlockId::try_from("s-recall").unwrap();
    session.steer(text("temporary steer"), steer_id.clone()).unwrap();
    let _ = release_answer.send(());

    // Wait until the compaction summary request is in flight, then recall the steer.
    until(|| provider.requests().len() == 2).await;
    assert!(session.cancel_pending_steer(&steer_id));
    let _ = release_summary.send(());

    running.await.unwrap();

    assert_eq!(
        provider.requests().len(),
        2,
        "recalling the only steer during compaction must not trigger a third request"
    );
    assert_eq!(provider.remaining(), 1);
}

// Reproduces Finding 6: retire_all_reasoning must preserve non-reasoning
// Opaque block entries (such as Claude Code hosted search records).
#[test]
fn retire_all_reasoning_preserves_non_reasoning_opaque_entries() {
    let model = small_model();
    let held = jush_agent_store::media::HeldMedia::default();
    let search_entry = Entry::new("claude-code", &json!({
        "type": "assistant",
        "message": {"content": [{"type": "server_tool_use", "name": "web_search"}]}
    }))
    .unwrap();
    let reasoning_entry = Entry::new("codex:", &json!({
        "type": "reasoning",
        "id": "rs_1"
    }))
    .unwrap();
    let blocks = vec![
        Block::Opaque(jush_shared_types::OpaqueBlock {
            id: BlockId::try_from("op-search").unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: model.clone(),
            call_id: Some("ws_1".into()),
            status: jush_shared_types::OpaqueStatus::Completed,
            view: jush_shared_types::OpaqueView::Search {
                action: jush_shared_types::SearchAction::Web {
                    queries: vec!["rust".into()],
                },
                sources: Vec::new(),
            },
            ended_at: None,
            run: None,
            entries: vec![search_entry.clone()],
        }),
        Block::Opaque(jush_shared_types::OpaqueBlock {
            id: BlockId::try_from("op-mixed").unwrap(),
            created_at: Timestamp::UNIX_EPOCH,
            request: None,
            model: model.clone(),
            call_id: None,
            status: jush_shared_types::OpaqueStatus::Completed,
            view: jush_shared_types::OpaqueView::Other {
                vendor: "stub".into(),
                name: "mixed".into(),
            },
            ended_at: None,
            run: None,
            entries: vec![reasoning_entry, search_entry.clone()],
        }),
    ];
    let view = ModelView::of(0, &blocks, &held).unwrap();
    let request = RequestView::new(&view, &model.model, taking(None, None), &[])
        .with_retire_all_reasoning(true);
    let replayed = replay(&request);
    assert_eq!(replayed.blocks.len(), 2);
    assert_eq!(
        replayed.blocks[0].entries,
        vec![search_entry.clone()],
        "hosted search entries must survive retire_all_reasoning"
    );
    assert_eq!(
        replayed.blocks[1].entries,
        vec![search_entry],
        "mixed opaque block must retain its non-reasoning entries"
    );
}

// Pure in-memory ReasoningReplay checks across entries sharing a vendor tag: sub-millisecond.
#[test]
fn reasoning_replay_matches_shared_vendor_tag_across_entries_and_excludes_non_replaying_wires() {
    let personal_model = model_of("openai-personal", "gpt-test");
    let work_model = model_of("openai-work", "gpt-test");
    let sig = responses_sig("openai:", 3_800); // 550 tokens
    let held = jush_agent_store::media::HeldMedia::default();
    let thought = Block::Thinking(jush_shared_types::ThinkingBlock {
        id: BlockId::try_from("th-openai").unwrap(),
        created_at: Timestamp::UNIX_EPOCH,
        request: None,
        model: personal_model.clone(),
        text: String::new(),
        signature: Some(sig),
        ended_at: None,
        run: None,
        text_length: None,
        entries: Vec::new(),
    });
    let view = ModelView::of(0, std::slice::from_ref(&thought), &held).unwrap();

    // Another OpenAI API key entry (`openai-work`) shares the `"openai:"`
    // signature tag, so both estimation and recovery see the replayed reasoning.
    let work_responses = RequestView::new(&view, &work_model.model, taking(None, None), &[])
        .with_provider("openai-work")
        .with_reasoning_replay(jush_provider_common::ReasoningReplay::SignatureTag(
            "openai:".to_owned(),
        ));
    assert_eq!(block_tokens(&thought, &work_responses), 550);
    assert!(work_responses.has_active_signed_reasoning(std::slice::from_ref(&thought)));

    // Codex (`"codex:"`) does not replay `"openai:"` signatures.
    let codex = RequestView::new(&view, &work_model.model, taking(None, None), &[])
        .with_provider("codex")
        .with_reasoning_replay(jush_provider_common::ReasoningReplay::SignatureTag(
            "codex:".to_owned(),
        ));
    assert_eq!(block_tokens(&thought, &codex), 0);
    assert!(!codex.has_active_signed_reasoning(std::slice::from_ref(&thought)));

    // Chat Completions (`ReasoningReplay::None`) replays no reasoning even on
    // the same provider entry.
    let chat_wire = RequestView::new(&view, &personal_model.model, taking(None, None), &[])
        .with_provider("openai-personal")
        .with_reasoning_replay(jush_provider_common::ReasoningReplay::None);
    assert_eq!(block_tokens(&thought, &chat_wire), 0);
    assert!(!chat_wire.has_active_signed_reasoning(std::slice::from_ref(&thought)));

    // Claude Code (`EntryOwner("claude-code:")`) tracks its own recorded entries.
    let cc_entry = Entry::new("claude-code:", &json!({"type": "assistant"})).unwrap();
    let cc_thought = Block::Thinking(jush_shared_types::ThinkingBlock {
        id: BlockId::try_from("th-cc").unwrap(),
        created_at: Timestamp::UNIX_EPOCH,
        request: None,
        model: model_of("claude-code", "claude-test"),
        text: "thinking".into(),
        signature: Some("raw-sig".into()),
        ended_at: None,
        run: None,
        text_length: None,
        entries: vec![cc_entry],
    });
    let cc_view = ModelView::of(0, std::slice::from_ref(&cc_thought), &held).unwrap();
    let cc_req = RequestView::new(&cc_view, &work_model.model, taking(None, None), &[])
        .with_provider("claude-code")
        .with_reasoning_replay(jush_provider_common::ReasoningReplay::EntryOwner(
            "claude-code:",
        ));
    assert!(cc_req.has_active_signed_reasoning(std::slice::from_ref(&cc_thought)));
    assert!(!cc_req.has_active_signed_reasoning(std::slice::from_ref(&thought)));
}

// One session of five scripted requests: a few milliseconds.
#[tokio::test(flavor = "local")]
async fn a_users_turn_that_a_schedule_joined_stays_theirs_after_a_compaction_and_a_retry() {
    let (held, release) = gated_turn(vec![event::tool_call("c1", "work", json!({})), event::response(200, 0)]);
    let provider = ScriptedRuntime::new([
        held,
        Turn::Events(vec![event::tool_call("c2", "work", json!({})), event::response(900, 0)]),
        answer("the summary"),
        Turn::Events(vec![
            event::tool_call("c3", "work", json!({})),
            event::error("overloaded", Some(ErrorCode::Overloaded)),
        ]),
        Turn::Events(vec![event::text("done"), event::response(200, 0)]),
    ]);
    let store = MemoryTreeStore::new();
    let work = tool("work", |_| Box::pin(async { Ok(output("ok")) }));
    let config = SessionConfig {
        retry: jush_agent_session::RetryPolicy {
            max_failing: std::time::Duration::from_secs(3),
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::from_secs(1),
        },
        ..SessionConfig::default()
    };
    let session = start(&provider, vec![work], &store, config).await;
    session.update_model(ModelSwitch { model: Box::new(small_model()), runtime: None }).unwrap();
    let running = session.send(long_message(), turn("t1")).unwrap();
    until(|| provider.requests().len() == 1).await;
    session.steer_message(scheduled_message("run1")).unwrap();
    let _ = release.send(());
    running.await.unwrap();
    session.settled().await;

    assert_eq!(provider.remaining(), 0);
    assert_asked_answer(&session, &store, "done");
}
