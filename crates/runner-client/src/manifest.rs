//! Building manifests from a command set (`crates/runner-jobs/src/commands/mod.rs`): the backend's catalog of command packages,
//! fixed at startup, pins each declared native command to its package's
//! descriptor, and a job carries the resulting selection.

use std::cell::OnceCell;
use std::rc::Rc;

use jush_command_protocol::{ArtifactLocation, PackageArtifact, PackageDescriptor};
use jush_device_interface::CommandSet;
use jush_runner_protocol::manifest::{Manifest, ManifestError};
use futures_util::future::LocalBoxFuture;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Where a runner downloads a package's executable: a signed URL the backend
/// makes, or a path on the runner's machine in tests. `cancel` ends when the
/// work that asked no longer runs.
pub trait ArtifactResolver {
    fn resolve(
        &self,
        artifact: &PackageArtifact,
        target: &str,
        cancel: CancellationToken,
    ) -> LocalBoxFuture<'static, Result<ArtifactLocation, String>>;
}

/// The command packages commands bind to, and where their executables are.
#[derive(Clone)]
pub struct CommandCatalog {
    packages: Rc<[PackageDescriptor]>,
    resolver: Rc<dyn ArtifactResolver>,
}

impl CommandCatalog {
    /// A catalog whose descriptors are valid and whose package ids are
    /// unique.
    pub fn new(
        packages: Vec<PackageDescriptor>,
        resolver: Rc<dyn ArtifactResolver>,
    ) -> Result<Self, ManifestError> {
        Manifest::build([], packages.iter().cloned())?;
        Ok(Self {
            packages: packages.into(),
            resolver,
        })
    }

    /// Every package of the catalog.
    pub(crate) fn packages(&self) -> Vec<PackageDescriptor> {
        self.packages.to_vec()
    }

    pub(crate) fn resolver(&self) -> Rc<dyn ArtifactResolver> {
        self.resolver.clone()
    }

    /// The manifest of `commands`: each native command pinned to the
    /// descriptor of its package in this catalog.
    pub fn select(&self, commands: &CommandSet) -> Result<CommandSelection, ManifestError> {
        let manifest = Manifest::build(
            commands.declarations().cloned(),
            self.packages.iter().cloned(),
        )?;
        let wire = serde_json::to_value(&manifest)?;
        Ok(CommandSelection(Rc::new(Selection {
            manifest,
            wire,
            catalog: self.clone(),
            native_only: OnceCell::new(),
        })))
    }
}

/// A manifest, and the resolver of its packages' executables: what a job
/// pins.
#[derive(Clone)]
pub struct CommandSelection(Rc<Selection>);

struct Selection {
    manifest: Manifest,
    /// The manifest as the wire carries it, written once.
    wire: Value,
    /// The catalog it was selected from.
    catalog: CommandCatalog,
    /// Lazily computed projection holding native-only commands for restricted
    /// devices.
    native_only: OnceCell<Option<CommandSelection>>,
}

impl CommandSelection {
    pub fn manifest(&self) -> &Manifest {
        &self.0.manifest
    }

    /// The selection of `commands` from the catalog this one came from.
    pub fn of(&self, commands: &CommandSet) -> Result<CommandSelection, ManifestError> {
        self.0.catalog.select(commands)
    }

    /// Projects this selection to native-only commands for restricted devices,
    /// dropping every RPC leaf (recording each under
    /// [`crate::RESTRICTED_RPC_REFUSAL`]) and returning `None` if no native
    /// commands remain.
    pub fn native_only(&self) -> Option<CommandSelection> {
        self.0
            .native_only
            .get_or_init(|| {
                let manifest = self
                    .0
                    .manifest
                    .native_only(crate::RESTRICTED_RPC_REFUSAL)
                    .ok()??;
                let wire = serde_json::to_value(&manifest).ok()?;
                Some(CommandSelection(Rc::new(Selection {
                    manifest,
                    wire,
                    catalog: self.0.catalog.clone(),
                    native_only: OnceCell::new(),
                })))
            })
            .clone()
    }

    pub fn hash(&self) -> &str {
        &self.0.manifest.hash
    }

    pub(crate) fn wire(&self) -> &Value {
        &self.0.wire
    }

    pub(crate) fn packages(&self) -> Vec<PackageDescriptor> {
        self.0.manifest.packages.values().cloned().collect()
    }

    pub(crate) fn resolver(&self) -> Rc<dyn ArtifactResolver> {
        self.0.catalog.resolver.clone()
    }
}
