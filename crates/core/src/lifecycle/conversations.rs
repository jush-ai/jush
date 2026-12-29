//! The conversation idle clock.
//!
//! A conversation that has not been active for the idle window (`super`) has
//! every device it reaches, primary or attached, told to let go of it.
//!
//! - Its watch starts with the conversation's first device admission and ends once
//!   it released.
//! - A won target switch starts it again, so a deadline of the old binding never
//!   releases the new one.
//! - A release its keeper asked for, as an archive does, ends it.
//!
//! # The release
//!
//! The release is one generic runner message, sent to each connected device's
//! runner (`crates/core-device-access/src/access.rs`). Telling takes no file
//! gate beyond the transition's own commit, wakes nothing, stores nothing and
//! waits for no device. It also goes to the device a conversation stops using (a
//! target switch, a leave) and to every device when the conversation's keeper
//! releases it (`Core::release`) or it is deleted.
//!
//! The runner forwards it to each resident on the device, which ends
//! whatever it holds for the conversation (the browser closes its Chrome and
//! its tabs).
//!
//! It says whether the conversation is over: its keeper's release and a
//! deletion say so, the idle clock, a target switch and a leave do not. The
//! runner removes the conversation's recordings only when it is, and a runner
//! that was offline then learns it from its hello, which names the released
//! conversations (`crates/runner-jobs/src/scratch.rs`).
//!
//! It can be sent without checking what runs there because no job of the
//! conversation runs there when it is sent: the keeper's and the idle clock
//! send it only while the backend holds the conversation's file gate, and
//! every job runs in a lease of that gate; a move and a leave send it once
//! the jobs of the conversation on the device they left ended
//! (`crates/core-device-access/src/transition.rs`). Repeating one is
//! harmless, and it never starts a resident.
//!
//! # What a device holds
//!
//! The message is an effort, never a record: a runner that is away or loses it
//! keeps what it holds until its next connection, whose hello names the
//! conversations it is to hold (`crates/core/src/adoption.rs`)
//! and has it release every other. A device is to hold a conversation that is not
//! released, deleted or left by it, and that the idle clock did not
//! release; a conversation used on a device again is held there again, since its
//! next admission ends its release, starts the watch afresh and takes it off
//! the idle-released ones. The idle-released conversations are kept in memory only: after a
//! restart of the backend a runner told nothing meanwhile is named them again,
//! which releases nothing it still holds for a conversation in use, as a
//! release never starts a resident and the next use starts them.
//!
//! A release that does not end in an answer is logged with the device and the
//! reason, and changes nothing. A release has no time limit; the connection's
//! own liveness ends it when the device is gone.
//!
//! A release, a move and a leave are changes a user waits for, and none waits
//! for a device's cleanup, so the watch ends as soon as its release is sent.
//!
//! Forking releases nothing.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use jush_core_idle_watch::{Activity, IdlePolicy, Retirement};
use jush_web_api_protocol::ids::ConversationId;
use tokio_util::task::AbortOnDropHandle;
use tracing::Instrument as _;

use crate::Core;
use jush_core_device_access::root_of;

/// The idle watch of each conversation that reached a device.
#[derive(Default)]
pub(crate) struct ConversationWatches {
    watches: RefCell<HashMap<ConversationId, AbortOnDropHandle<()>>>,
    /// The conversations whose idle watch released them and that no device
    /// admission has started again: what the devices' `hello` does not name as
    /// held. Not stored; see the module's § What a device holds.
    released: RefCell<HashSet<ConversationId>>,
}

impl Core {
    /// What the conversation is doing: a turn of its tree, an operation
    /// holding its file gate, or a user stream someone has open.
    pub fn conversation_activity(&self, id: &ConversationId) -> Activity {
        let device = self.conversations().existing(id).map_or_else(Activity::default, |slot| {
            Activity::of(&slot.file_gate().state()).and(Activity::of(&slot.streams.state()))
        });
        match self.agent().tree(&root_of(id)) {
            Some(tree) => device.and(Activity::of(&tree.admission().state())),
            None => device,
        }
    }

    /// Whether the conversation's idle watch runs: from its first device
    /// admission until it released the conversation or was ended.
    pub(crate) fn tracks_idle(&self, id: &ConversationId) -> bool {
        self.idle_watches()
            .watches
            .borrow()
            .get(id)
            .is_some_and(|watch| !watch.is_finished())
    }

    /// Starts the conversation's idle watch unless one runs, as each device
    /// admission does.
    pub(crate) fn track_idle(&self, id: &ConversationId) {
        if self.is_closing() || self.tracks_idle(id) {
            return;
        }
        self.idle_watches().released.borrow_mut().remove(id);
        let policy = ConversationIdle {
            core: Rc::downgrade(&self.this()),
            id: id.clone(),
        };
        let lifecycle = &self.services().lifecycle;
        let watch = jush_core_idle_watch::watch(
            policy,
            lifecycle.idle_window,
            lifecycle.idle_poll,
            self.tasks().clone(),
        )
        .instrument(tracing::info_span!("idle_watch", conversation = %id));
        let watch = AbortOnDropHandle::new(self.tasks().spawn_local(watch));
        self.idle_watches()
            .watches
            .borrow_mut()
            .insert(id.clone(), watch);
    }

    /// Starts the conversation's idle watch again, as a won target switch
    /// does.
    pub(crate) fn restart_idle(&self, id: &ConversationId) {
        self.stop_idle(id);
        self.track_idle(id);
    }

    /// The conversations the idle clock released and nothing used on a device
    /// since.
    pub(crate) fn idle_released(&self) -> HashSet<ConversationId> {
        self.idle_watches().released.borrow().clone()
    }

    /// Ends the conversation's idle watch, as its keeper's release does; an
    /// idle release already running finishes.
    pub(crate) fn stop_idle(&self, id: &ConversationId) {
        self.idle_watches().watches.borrow_mut().remove(id);
    }

    /// A deleted conversation no longer participates in a runner's hello.
    pub(crate) fn forget_idle(&self, id: &ConversationId) {
        self.stop_idle(id);
        self.idle_watches().released.borrow_mut().remove(id);
    }

    /// Ends every conversation's idle watch, for the core's close.
    pub(crate) fn stop_idle_watches(&self) {
        self.idle_watches().watches.borrow_mut().clear();
    }
}

/// The idle rule for a conversation on its devices.
struct ConversationIdle {
    core: Weak<Core>,
    id: ConversationId,
}

impl ConversationIdle {
    fn core(&self) -> Result<Rc<Core>, String> {
        self.core
            .upgrade()
            .ok_or_else(|| "the core is gone".to_owned())
    }
}

impl IdlePolicy for ConversationIdle {
    async fn check(&self) -> Result<Activity, String> {
        Ok(self.core()?.conversation_activity(&self.id))
    }

    async fn reserve(&self) -> Result<Option<Retirement>, String> {
        let core = self.core()?;
        let tree = match core.agent().tree(&root_of(&self.id)) {
            Some(tree) => match tree.admission().try_reserve() {
                Some(reservation) => Some(reservation),
                None => return Ok(None),
            },
            None => None,
        };
        let Some(files) = core
            .conversations()
            .slot(&self.id)
            .file_gate()
            .try_reserve()
        else {
            return Ok(None);
        };
        let id = self.id.clone();
        Ok(Some(Box::pin(async move {
            let _held = (files, tree);
            let record = core
                .device_core()
                .owned_conversation(&id)
                .await
                .map_err(|error| error.to_string())?;
            core
                .device_core()
                .release_everywhere(&record)
                .await
                .map_err(|error| error.to_string())?;
            // Let the watch awaiting this retirement finish. A new device
            // admission after the reservation drops needs a fresh watch,
            // even if the old task hasn't returned yet.
            let watches = core.idle_watches();
            if let Some(watch) = watches.watches.borrow_mut().remove(&id) {
                drop(watch.detach());
                watches.released.borrow_mut().insert(id);
            }
            Ok(())
        })))
    }

    async fn changed(&self) {
        let Ok(core) = self.core() else {
            return std::future::pending().await;
        };
        let mut files = core.conversations().slot(&self.id).file_gate().subscribe();
        // The subscription keeps this gate in the lookup table.
        let _ = files.changed().await;
    }
}
