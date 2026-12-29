//! A program can register a built-in before or after it opens a directory.
//! An unregistered plugin creates no tables. An existing index still guards
//! its work when the program omits the plugin or the user turns it off.

use std::cell::Cell;
use std::rc::Weak;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jush_core::Core;
use jush_core::control::Control;
use jush_core_store::StorageError;
use jush_core_store::store::CoreStore;
use jush_plugin_host::SwitchError;
use jush_plugin_host::store::StoreError;
use tokio::sync::Mutex;

use crate::index::{Index, Sharing};
use crate::{PLUGIN, Runtime};

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Absent,
    Held,
    Off,
    On,
}

#[derive(Clone)]
pub struct Program {
    index: Index,
    phase: Phase,
    gate: Arc<Gate>,
}

#[derive(Default)]
pub(crate) struct Gate(AtomicBool);

impl Gate {
    pub(crate) fn pause(&self) { self.0.store(true, Ordering::Release) }
    fn resume(&self) { self.0.store(false, Ordering::Release) }
}

impl Sharing for Gate {
    fn ready(&self, _: &rusqlite::Connection) -> Result<(), StorageError> {
        if self.0.load(Ordering::Acquire) { Err(StorageError::Closed) } else { Ok(()) }
    }
}

pub(crate) struct Installation {
    phase: Cell<Phase>,
    gate: Arc<Gate>,
    switching: Mutex<()>,
}

impl Program {
    /// Finish a migration before the host takes up jobs and interrupted turns.
    pub async fn prepare(store: &CoreStore, registered: bool) -> Result<Self, StorageError> {
        let gate = Arc::new(Gate::default());
        let index = Index::new(store.clone(), gate.clone());
        let phase = if index.install(registered).await? {
            index.import_legacy().await?;
            if !registered { Phase::Held }
            else if store.user_plugins().await?.get(PLUGIN) == Some(&false) { Phase::Off }
            else { Phase::On }
        } else { Phase::Absent };
        if phase != Phase::On { gate.pause() }
        Ok(Self { index, phase, gate })
    }

    pub fn start(self, core: Weak<Core>) -> Runtime {
        let mut runtime = Runtime::new(core, self.index);
        runtime.program = Some(Installation {
            phase: Cell::new(self.phase), gate: self.gate, switching: Mutex::new(()),
        });
        runtime
    }
}

impl Runtime {
    pub(crate) fn enabled(&self) -> bool {
        self.program.as_ref().is_none_or(|p| p.phase.get() == Phase::On)
    }

    pub(crate) fn has_index(&self) -> bool {
        self.program.as_ref().is_none_or(|p| p.phase.get() != Phase::Absent)
    }

    /// A second program added the plugin to a process with open cores.
    pub async fn register(core: &Core) -> Result<(), StorageError> {
        let owner = Self::installed(core).ok_or(StorageError::Closed)?;
        let Some(program) = &owner.program else { return Ok(()) };
        let _switch = program.switching.lock().await;
        match program.phase.get() {
            Phase::On | Phase::Off => return Ok(()),
            Phase::Absent => { owner.index.install(true).await?; }
            Phase::Held => {}
        }
        if core.plugins().is_on(PLUGIN).await? {
            program.gate.resume();
            program.phase.set(Phase::On);
            owner.started();
            core.restore_held();
        } else {
            program.phase.set(Phase::Off);
        }
        Ok(())
    }

    /// Refuse to leave an active assignment or an undelivered report half
    /// switched. The index writer orders this check with command admission.
    pub async fn switch(core: &Core, enabled: bool) -> Result<bool, SwitchError> {
        let owner = Self::installed(core).ok_or_else(|| SwitchError::UnknownPlugin(PLUGIN.to_owned()))?;
        let Some(program) = &owner.program else { return Err(SwitchError::Fixed(PLUGIN.to_owned())) };
        let _switch = program.switching.lock().await;
        match program.phase.get() {
            Phase::Absent | Phase::Held => return Err(SwitchError::UnknownPlugin(PLUGIN.to_owned())),
            Phase::On if !enabled => {
                if !owner.state.ready.get() { return Ok(false) }
                if !owner.index.pause(program.gate.clone()).await.map_err(StoreError::new)? {
                    return Ok(false);
                }
            }
            Phase::Off if enabled => {}
            _ => return Ok(true),
        }
        let changed = match core.plugins().switch(PLUGIN, enabled).await {
            Ok(changed) => changed,
            Err(error) => {
                if !enabled { program.gate.resume() }
                return Err(error);
            }
        };
        if enabled {
            program.gate.resume();
            program.phase.set(Phase::On);
            owner.started();
            core.restore_held();
        } else {
            program.phase.set(Phase::Off);
        }
        if let Some(changed) = changed { core.apply_plugin_switch(PLUGIN, changed).await }
        Ok(true)
    }
}
