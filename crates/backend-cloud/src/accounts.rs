//! The machines of subscription accounts: the Subscriptions machine and the
//! machines of one account each, as the server makes and removes them.
//!
//! ```text
//!  a sign-in without a proxy ----> the Subscriptions machine, made once
//!  a sign-in through a proxy, --> a machine of the account's own, held
//!  or on a server that gives      until the sign-in ended
//!  each account one                         |
//!                                           v
//!                        no account is on it and no sign-in holds it:
//!                        the sweep removes it with its storage
//! ```
//!
//! The server's record of each is in its control database, and
//! [`CloudServices`] keeps them in memory; the core that holds one has a
//! record of its device, as of any.

use std::collections::HashSet;
use std::sync::{Arc, PoisonError};

use jush_backend_database::account_machines::{AccountMachine, AccountMachineKind};
use jush_core_store::StorageError;
use jush_core_store::devices::{NewDevice, new_device_id};
use jush_core_sync::Part;
use jush_web_api_protocol::ids::{DeviceId, ProxyId, UserId};

use crate::machine::{MachineKind, ManagedMachine};
use crate::{CloudCore, CloudServices};

/// The name of the Subscriptions machine, which no page shows.
const SUBSCRIPTIONS_NAME: &str = "Subscriptions";
/// The name of an account's machine, which no page shows.
const ACCOUNT_NAME: &str = "Account";

/// A machine a sign-in made, which no sweep removes while this lives.
pub struct SignInMachine {
    pub device: DeviceId,
    services: Arc<CloudServices>,
}

impl Drop for SignInMachine {
    fn drop(&mut self) {
        let mut held = self.services.signing_in.lock().unwrap_or_else(PoisonError::into_inner);
        held.remove(&self.device);
    }
}

impl CloudServices {
    /// The machine of accounts whose device is `device`.
    pub fn account_machine(&self, device: &DeviceId) -> Option<AccountMachine> {
        let machines = self.account_machines.read().unwrap_or_else(PoisonError::into_inner);
        machines.get(device).cloned()
    }

    /// The machines of one account each that `of` picks.
    pub(crate) fn own_machines(&self, of: impl Fn(&AccountMachine) -> bool) -> Vec<AccountMachine> {
        let machines = self.account_machines.read().unwrap_or_else(PoisonError::into_inner);
        machines
            .values()
            .filter(|machine| machine.kind == AccountMachineKind::Account && of(machine))
            .cloned()
            .collect()
    }

    /// The users with accounts on machines of their own.
    pub fn account_machine_owners(&self) -> HashSet<UserId> {
        self.own_machines(|_| true).into_iter().map(|machine| machine.owner).collect()
    }

    /// The machines of `owner`'s accounts that have one of their own.
    pub fn machines_of(&self, owner: &UserId) -> Vec<AccountMachine> {
        self.own_machines(|machine| machine.owner == *owner)
    }

    /// The machine the manager runs for `device`: a machine of accounts, or a
    /// user's Cloud.
    pub(crate) fn managed_machine(&self, device: DeviceId) -> ManagedMachine {
        let kind = self.account_machine(&device).map_or(MachineKind::Cloud, |machine| machine.kind.into());
        ManagedMachine { id: device, kind }
    }

    /// Has the account's machine `device` connect through `proxy` from its next
    /// start, none for the server; false when that proxy or the machine is
    /// gone.
    pub async fn set_account_machine_proxy(
        &self,
        device: &DeviceId,
        proxy: Option<ProxyId>,
    ) -> Result<bool, StorageError> {
        if !self.control.set_account_machine_proxy(device.clone(), proxy.clone()).await? {
            return Ok(false);
        }
        self.change(device, |machine| machine.proxy = proxy);
        Ok(true)
    }

    pub(crate) async fn record_account_machine_boot(&self, device: &DeviceId) -> Result<(), StorageError> {
        let booted_at = self.control.record_account_machine_boot(device.clone()).await?;
        self.change(device, |machine| machine.booted_at = Some(booted_at));
        Ok(())
    }

    pub(crate) async fn forget_account_machine(&self, device: &DeviceId) -> Result<(), StorageError> {
        self.control.remove_account_machine(device.clone()).await?;
        self.account_machines.write().unwrap_or_else(PoisonError::into_inner).remove(device);
        Ok(())
    }

    fn keep(&self, machine: AccountMachine) {
        let mut machines = self.account_machines.write().unwrap_or_else(PoisonError::into_inner);
        machines.insert(machine.device.clone(), machine);
    }

    fn change(&self, device: &DeviceId, change: impl FnOnce(&mut AccountMachine)) {
        let mut machines = self.account_machines.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(machine) = machines.get_mut(device) {
            change(machine);
        }
    }

    fn signs_in(&self, device: &DeviceId) -> bool {
        self.signing_in.lock().unwrap_or_else(PoisonError::into_inner).contains(device)
    }
}

impl dyn CloudCore {
    /// The Subscriptions machine, made on its first use, for the core of the
    /// instance's master, which holds it.
    pub async fn subscriptions_machine(&self) -> Result<DeviceId, StorageError> {
        let machine = self.control().subscriptions_machine_or_add(new_device_id(), self.user().clone()).await?;
        let device = machine.device.clone();
        self.cloud_services().keep(machine);
        self.record_machine(device.clone(), SUBSCRIPTIONS_NAME).await?;
        Ok(device)
    }

    /// A new machine for an account of the user's that signs in, which
    /// connects through `proxy`, none for the server; none when that proxy is
    /// gone.
    pub async fn new_account_machine(&self, proxy: Option<ProxyId>) -> Result<Option<SignInMachine>, StorageError> {
        let device = new_device_id();
        let services = self.cloud_services();
        // Held before its record exists, so no sweep takes it meanwhile.
        services.signing_in.lock().unwrap_or_else(PoisonError::into_inner).insert(device.clone());
        let held = SignInMachine {
            device: device.clone(),
            services: services.clone(),
        };
        let Some(machine) = self.control().add_account_machine(device.clone(), self.user().clone(), proxy).await? else {
            return Ok(None);
        };
        services.keep(machine);
        self.marks().mark(Part::AccountMachines);
        self.record_machine(device.clone(), ACCOUNT_NAME).await?;
        tracing::info!(event = "account_machine.created", device_id = %device, user = %self.user(), "a sign-in made a machine of the account's own");
        Ok(Some(held))
    }

    /// The core's record of the machine `device`. Its token is issued when it
    /// boots.
    async fn record_machine(&self, device: DeviceId, name: &str) -> Result<(), StorageError> {
        let new = NewDevice {
            name: Some(name.to_owned()),
            accounts_only: true,
            ..NewDevice::default()
        };
        self.ensure_device(device, new).await?;
        Ok(())
    }

    /// Removes the user's machines of accounts' own that no account is on and
    /// no sign-in holds, with their storage; one sweep at a time.
    pub async fn sweep_account_machines(&self) {
        let _one = self.cloud().sweeping.lock().await;
        let services = self.cloud_services();
        for AccountMachine { device, .. } in services.machines_of(self.user()) {
            // A sign-in lets its machine go only once its account is recorded,
            // so the read after this finds an account of one that ended.
            if services.signs_in(&device) {
                continue;
            }
            match self.store().account_ids_on(device.clone()).await {
                Ok(on) if on.is_empty() => {}
                Ok(_) => continue,
                Err(error) => {
                    tracing::warn!(event = "account_machine.sweep_failed", device_id = %device, %error, "whether an account is on the machine could not be read");
                    continue;
                }
            }
            if let Err(error) = self.remove_account_machine(&device).await {
                tracing::warn!(event = "account_machine.remove_failed", device_id = %device, %error, "a machine no account is on was not removed; the next sweep tries again");
            }
        }
    }
}
