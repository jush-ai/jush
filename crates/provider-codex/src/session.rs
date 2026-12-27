//! What a session keeps between its Codex requests: the WebSocket every
//! Responses provider keeps (`crates/provider-common/src/responses_socket/mod.rs`),
//! and the backend's own turn routing, `x-codex-turn-state`.

use std::{cell::RefCell, rc::Rc};

use http::HeaderMap;
use jush_provider_common::responses_socket::KeptSocket;

/// The response and request header carrying the Codex backend's per-turn
/// sticky-routing token.
pub(crate) const TURN_STATE_HEADER: &str = "x-codex-turn-state";

/// Shared handle to one session's Codex transport state, also borrowed by its
/// sequential compaction copy (`for_compaction`), never shared across
/// concurrent runs.
#[derive(Clone, Default)]
pub(crate) struct Session {
    pub(crate) socket: KeptSocket,
    routing: Rc<RefCell<Routing>>,
}

#[derive(Default)]
struct Routing {
    account_id: Option<String>,
    turn_id: Option<String>,
    turn_state: Option<String>,
}

impl Session {
    /// Updates turn tracking when `turn_id` starts a new turn: clears
    /// `x-codex-turn-state` (never sent across turns) while keeping the open
    /// WebSocket and continuation baseline across turns of the same session.
    pub(crate) fn begin_turn(&self, turn_id: &str) {
        let mut routing = self.routing.borrow_mut();
        if routing.turn_id.as_deref() != Some(turn_id) {
            routing.turn_id = Some(turn_id.to_owned());
            routing.turn_state = None;
        }
    }

    /// Resets connection and routing state when the owning account changes.
    pub(crate) fn ensure_account(&self, account_id: &str) {
        let mut routing = self.routing.borrow_mut();
        if routing.account_id.as_deref() != Some(account_id) {
            self.socket.drop_socket("account_changed");
            routing.turn_state = None;
            routing.account_id = Some(account_id.to_owned());
        }
    }

    /// Current turn's sticky-routing token, if captured.
    pub(crate) fn turn_state(&self) -> Option<String> {
        self.routing.borrow().turn_state.clone()
    }

    /// Captures the turn's first `x-codex-turn-state` token; subsequent values
    /// within the same turn keep the first token unchanged.
    pub(crate) fn record_turn_state(&self, value: &str) {
        let mut routing = self.routing.borrow_mut();
        if !value.is_empty() && routing.turn_state.is_none() {
            routing.turn_state = Some(value.to_owned());
        }
    }

    /// Captures `x-codex-turn-state` from HTTP or WebSocket handshake headers.
    pub(crate) fn capture_turn_state_headers(&self, headers: &HeaderMap) {
        if let Some(value) = headers.get(TURN_STATE_HEADER).and_then(|value| value.to_str().ok()) {
            self.record_turn_state(value);
        }
    }

    /// Closes the kept WebSocket and clears all session state.
    pub(crate) fn close(&self) {
        self.socket.close();
        *self.routing.borrow_mut() = Routing::default();
    }
}
