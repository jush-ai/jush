//! The realtime role: a provider whose vendor holds a live session with a
//! program, over WebRTC.
//!
//! The provider only opens the session: it sends the program's offer with the
//! account's sign-in and answers the vendor's. What the session carries goes
//! between the program and the vendor, never through Jush's server.

use futures_util::future::BoxFuture;
use jush_shared_types::RealtimeKind;
use serde_json::Value;

use crate::ProviderHttp;
use crate::media::MediaAnswer;

/// A program's offer of a session.
#[derive(Debug, Clone)]
pub struct RealtimeOffer {
    pub kind: RealtimeKind,
    /// What the session is, in the vendor's terms: its instructions, its
    /// tools and what it remembers.
    pub session: Value,
    /// The program's WebRTC offer.
    pub sdp: String,
}

/// A session a vendor opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeStarted {
    /// The vendor's id of it.
    pub id: String,
    /// The vendor's WebRTC answer.
    pub sdp: String,
}

/// A provider that opens realtime sessions.
pub trait RealtimeMaker: Send + Sync {
    /// The vendor's name, as the user knows it.
    fn name(&self) -> &str;

    /// Whether the vendor holds sessions of `kind`.
    fn opens(&self, kind: RealtimeKind) -> bool;

    /// Opens the session `offer` describes, sent through `http`.
    ///
    /// A vendor that serves sessions only in some places refuses the others
    /// with [`ErrorCode::PermissionDenied`](crate::ErrorCode::PermissionDenied):
    /// the same offer may be taken from elsewhere.
    fn start<'a>(&'a self, http: &'a ProviderHttp, offer: &'a RealtimeOffer) -> BoxFuture<'a, MediaAnswer<RealtimeStarted>>;
}
