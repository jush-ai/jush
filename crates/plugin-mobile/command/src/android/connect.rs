//! Connecting Android phones to this device's adb, over the network the two
//! share (`crates/plugin-mobile/command/src/android/phone.rs`).
//!
//! A phone is paired once, by the address and code it shows, and adb then
//! discovers it on the network and connects it by itself; where the network
//! carries no discovery, it is connected by its address. adb keeps the pairings
//! and the list of phones, and nothing here keeps one beside it.

use std::time::Duration;

use tokio::time::Instant;

use jush_command_package_mobile_protocol::mobile::ConnectedPhone;

use super::{
    adb::{Adb, Attached},
    phone::Phones,
};
use crate::error::MobileError;

/// How often adb is asked again while a phone comes.
const LOOK_AGAIN: Duration = Duration::from_millis(500);
/// How long adb takes at most to discover and connect a phone it was just
/// paired with; two seconds on a network that carries discovery.
const DISCOVERING: Duration = Duration::from_secs(10);
/// How long an address may take to answer adb, which on a network that drops
/// what no device takes waits minutes; a phone answers within a second.
const ANSWERING: Duration = Duration::from_secs(15);
/// How long a connected phone may take to say what it is.
const INTRODUCING: Duration = Duration::from_secs(10);

impl Phones {
    /// Pairs with the phone that shows `code` at `address`, and answers it once
    /// adb connected it; none when adb did not discover it.
    pub async fn pair(&self, address: &str, code: &str) -> Result<Option<ConnectedPhone>, MobileError> {
        let adb = self.server().await?;
        let guid = pair(&adb, address, code).await?;
        self.discovered(&adb, &guid).await
    }

    /// Connects the phone at `address`, its port 5555 without one.
    pub async fn connect(&self, address: &str) -> Result<ConnectedPhone, MobileError> {
        let adb = self.server().await?;
        let address = if address.contains(':') { address.to_owned() } else { format!("{address}:5555") };
        let said = answered(&adb, &format!("host:connect:{address}"), &address).await?;
        if !said.starts_with("connected to") && !said.starts_with("already connected") {
            return Err(MobileError::Unreachable(format!("adb did not connect {address}: {said}")));
        }
        self.introduced(&address).await
    }

    /// Ends adb's connection to the phone `native_id`.
    pub async fn disconnect(&self, native_id: &str) -> Result<(), MobileError> {
        let adb = self.server().await?;
        let listed = adb.devices().await.map_err(MobileError::Driver)?;
        let Some(phone) = listed.iter().find(|each| each.serial == native_id) else {
            return Err(MobileError::NoSimulator { query: native_id.to_owned(), unavailable: Vec::new() });
        };
        if !over_network(phone) {
            return Err(MobileError::Usage(format!("{native_id} is connected with a cable; unplug it to disconnect it")));
        }
        adb.ask(&format!("host:disconnect:{native_id}")).await.map_err(MobileError::Driver)?;
        Ok(())
    }

    /// The adb server, whose absence has a code of its own.
    async fn server(&self) -> Result<Adb, MobileError> {
        self.adb().await.map_err(|error| MobileError::NoAdb(error.to_string()))
    }

    /// The phone `guid` once adb discovered and connected it.
    async fn discovered(&self, adb: &Adb, guid: &str) -> Result<Option<ConnectedPhone>, MobileError> {
        let until = Instant::now() + DISCOVERING;
        while Instant::now() < until {
            let listed = adb.devices().await.map_err(MobileError::Driver)?;
            if let Some(phone) = listed.iter().find(|each| each.serial.starts_with(guid) && each.state == "device") {
                return self.introduced(&phone.serial).await.map(Some);
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
        Ok(None)
    }

    /// What the phone `serial`, just connected, says it is.
    async fn introduced(&self, serial: &str) -> Result<ConnectedPhone, MobileError> {
        let until = Instant::now() + INTRODUCING;
        loop {
            let phones = self.list().await.map_err(MobileError::Driver)?;
            let trouble = match phones.into_iter().find(|each| each.native_id == serial) {
                Some(phone) => match phone.link.and_then(|link| link.trouble) {
                    None => {
                        return Ok(ConnectedPhone { native_id: phone.native_id, name: phone.name, model: phone.model, os: phone.os });
                    }
                    Some(trouble) => trouble.to_string(),
                },
                None => "not listed".to_owned(),
            };
            if Instant::now() >= until {
                return Err(MobileError::Unreachable(format!("adb does not reach {serial}: {trouble}")));
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    }
}

/// Whether adb reaches the phone over the network: by its address, or by the
/// service it announces.
pub fn over_network(phone: &Attached) -> bool {
    phone.serial.contains(':') || phone.serial.ends_with("._tcp")
}

/// What adb says to `request`, which reaches for a phone at `address`.
async fn answered(adb: &Adb, request: &str, address: &str) -> Result<String, MobileError> {
    match tokio::time::timeout(ANSWERING, adb.ask(request)).await {
        Ok(said) => said.map_err(MobileError::Driver),
        Err(_) => Err(MobileError::Unreachable(format!(
            "nothing answered at {address} within {} seconds; check the address on the phone's Wireless debugging screen, and \
             that this device shares its network",
            ANSWERING.as_secs()
        ))),
    }
}

/// Pairs with `code` at `address`, and answers the name adb discovers the
/// phone by.
async fn pair(adb: &Adb, address: &str, code: &str) -> Result<String, MobileError> {
    let said = answered(adb, &format!("host:pair:{code}:{address}"), address).await?;
    said.split_once("[guid=")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(guid, _)| guid.to_owned())
        // adb says the same for a wrong code, an expired one and a phone whose
        // pairing screen closed.
        .ok_or_else(|| MobileError::NotPaired(format!("adb did not pair with {address}: {said}")))
}
