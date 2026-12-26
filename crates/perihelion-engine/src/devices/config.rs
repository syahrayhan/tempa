//! The device sources the user added, kept beside the settings and never part
//! of an export. Nothing connects to one before it is saved here.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::{Devices, Env, SourceState, pool, ssh};
use crate::engine::Engine;
use crate::error::{Error, Result};

const KEY: &str = "device_sources";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSource {
    pub id: String,
    pub label: String,
    #[serde(flatten)]
    pub kind: DeviceSourceKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DeviceSourceKind {
    Ssh {
        /// An SSH alias or `user@host`.
        target: String,
        port: Option<u16>,
        identity_file: Option<String>,
    },
    Simlock {
        /// The gateway's origin. Its token is in the Keychain.
        gateway_url: String,
        max_leases: u32,
        max_lease_minutes: u32,
    },
}

impl DeviceSource {
    /// A source with a fresh id.
    pub fn new(label: &str, kind: DeviceSourceKind) -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            label: label.to_owned(),
            kind,
        }
    }

    /// Trimmed, or why it can't be used.
    pub fn validated(mut self) -> Result<Self, String> {
        let id_ok = self.id.starts_with(|c: char| c.is_ascii_alphanumeric())
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !id_ok {
            return Err("The device source has no usable id.".into());
        }
        self.label = self.label.trim().to_owned();
        if self.label.is_empty() {
            return Err("Give the host a label.".into());
        }
        match &mut self.kind {
            DeviceSourceKind::Ssh {
                target,
                port,
                identity_file,
            } => {
                *target = target.trim().to_owned();
                // No leading `-`: ssh would read it as an option.
                if target.is_empty()
                    || target.starts_with('-')
                    || target.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err("Enter an SSH alias or user@host, without spaces.".into());
                }
                if *port == Some(0) {
                    return Err("The port is between 1 and 65535.".into());
                }
                *identity_file = identity_file
                    .take()
                    .map(|file| file.trim().to_owned())
                    .filter(|file| !file.is_empty());
                if identity_file
                    .as_ref()
                    .is_some_and(|file| file.chars().any(char::is_control))
                {
                    return Err("The identity file path can't be used.".into());
                }
            }
            DeviceSourceKind::Simlock {
                gateway_url,
                max_leases,
                max_lease_minutes,
            } => {
                // HTTPS, or plain HTTP on this computer only: the token goes there.
                let url = crate::limit_sources::source_url(gateway_url)?;
                if url.path() != "/" {
                    return Err("Enter the gateway's origin, such as \
                                https://gateway.example.ts.net:4700."
                        .into());
                }
                *gateway_url = url.as_str().trim_end_matches('/').to_owned();
                if !(1..=20).contains(max_leases) || !(5..=240).contains(max_lease_minutes) {
                    return Err("Keep the limits within the ranges shown.".into());
                }
            }
        }
        Ok(self)
    }
}

/// The token saved for the source with this id at this gateway.
pub(crate) type TokenOf = Arc<dyn Fn(&str, &str) -> Result<Option<String>, String> + Send + Sync>;

/// What a connection asks the engine before and while it connects.
#[derive(Clone)]
pub(crate) struct Wiring {
    /// "Use devices" is on.
    pub may_connect: Arc<dyn Fn() -> bool + Send + Sync>,
    pub token: TokenOf,
}

impl Devices {
    /// Makes the sources `next` the ones listed. One that did not change, and is
    /// not `renewed`, keeps its connection. The returned part ends the rest.
    pub(crate) fn set_sources(
        &self,
        next: &[DeviceSource],
        renewed: Option<&str>,
        wiring: &Wiring,
    ) -> impl FnOnce() + Send + use<> {
        let old = self.remotes();
        let next = next
            .iter()
            .map(|source| {
                let kept = old.iter().find(|(id, remote)| {
                    *id == source.id
                        && renewed != Some(id.as_str())
                        && remote.source() == Some(source)
                });
                let remote = match kept {
                    Some((_, remote)) => remote.clone(),
                    None => self.remote_for(source.clone(), wiring.clone()),
                };
                (source.id.clone(), remote)
            })
            .collect::<Vec<_>>();
        for (id, link) in super::lock(&self.testing).iter() {
            let removed = old.iter().any(|(other, _)| other == id)
                && next.iter().all(|(other, _)| other != id);
            if removed {
                link.cancel();
            }
        }
        self.set_remotes(next)
    }

    /// Runs "Test connection" for a machine over SSH, known here while it runs so
    /// a stop, a quit or removing the source `id` ends it. `stops` is read before
    /// anything said it may run.
    fn test_ssh(
        &self,
        id: &str,
        target: ssh::Target,
        stops: u64,
        cancel: &AtomicBool,
    ) -> Result<SourceState, String> {
        let link = Arc::new(ssh::Link::new(target, "test".into(), self.env.clone()));
        {
            let mut testing = super::lock(&self.testing);
            if self.closed.load(Ordering::SeqCst) || self.stops.load(Ordering::SeqCst) != stops {
                return Err(super::OFF.into());
            }
            testing.push((id.to_owned(), link.clone()));
        }
        let found = ssh::test(&link, &|| cancel.load(Ordering::SeqCst));
        super::lock(&self.testing).retain(|(_, other)| !Arc::ptr_eq(other, &link));
        found
    }

    fn remote_for(&self, source: DeviceSource, wiring: Wiring) -> Arc<dyn super::sources::Remote> {
        let closed = self.closed.clone();
        let quitting = closed.clone();
        let may_connect =
            Arc::new(move || !closed.load(Ordering::SeqCst) && (wiring.may_connect)());
        match source.kind.clone() {
            DeviceSourceKind::Ssh {
                target,
                port,
                identity_file,
            } => {
                let target = ssh::Target {
                    target,
                    port,
                    identity_file,
                };
                Arc::new(ssh::Ssh::new(source, target, self.env.clone(), may_connect))
            }
            DeviceSourceKind::Simlock {
                gateway_url,
                max_leases,
                max_lease_minutes,
            } => {
                let (id, gateway) = (source.id.clone(), gateway_url.clone());
                Arc::new(pool::Pool::new(pool::Setup {
                    source,
                    gateway: gateway_url,
                    max_leases,
                    max_minutes: max_lease_minutes,
                    root: self.root.clone(),
                    env: self.env.clone(),
                    token: Arc::new(move || (wiring.token)(&id, &gateway)),
                    may_connect,
                    quitting,
                }))
            }
        }
    }
}

impl Engine {
    /// The device sources the user added.
    pub fn device_sources(&self) -> Result<Vec<DeviceSource>> {
        let Some(raw) = self.inner.store.get_setting(KEY)? else {
            return Ok(Vec::new());
        };
        // One that can't be read, or used, is left out rather than guessed at.
        let saved: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap_or_default();
        Ok(saved
            .into_iter()
            .filter_map(|value| serde_json::from_value::<DeviceSource>(value).ok())
            .filter_map(|source| source.validated().ok())
            .collect())
    }

    /// Adds `source`, or replaces the one with its id. `token` is a pool's agent
    /// token, kept in the Keychain only, under its gateway: a pool still set up
    /// for another never reads it. `None` keeps the saved one, which is forgotten
    /// when the gateway changes.
    pub fn save_device_source(&self, source: DeviceSource, token: Option<&str>) -> Result<()> {
        let source = source.validated().map_err(Error::Invalid)?;
        let mut sources = self.device_sources()?;
        let old = sources.iter().find(|other| other.id == source.id);
        let before = old
            .and_then(gateway)
            .filter(|before| Some(*before) != gateway(&source));
        let token = token.map(str::trim).filter(|token| !token.is_empty());
        {
            let _writing = self.secrets_write();
            if let Some(before) = before {
                let deleted = self
                    .inner
                    .secrets
                    .delete(&self.device_account(&source.id, before));
                deleted.map_err(|e| Error::Invalid(format!("Couldn't forget the token: {e}.")))?;
            }
            if let (Some(token), Some(gateway)) = (token, gateway(&source)) {
                if token.chars().any(char::is_control) {
                    return Err(Error::Invalid(
                        "The token has characters that can't be sent.".into(),
                    ));
                }
                let account = self.device_account(&source.id, gateway);
                let written = self.inner.secrets.set(&account, token);
                written.map_err(|e| Error::Invalid(format!("Couldn't save the token: {e}.")))?;
            }
        }
        let renewed = token.map(|_| source.id.clone());
        match sources.iter_mut().find(|other| other.id == source.id) {
            Some(other) => *other = source,
            None => sources.push(source),
        }
        self.write_device_sources(&sources, renewed.as_deref())
    }

    /// Removes a source and its token.
    pub fn remove_device_source(&self, id: &str) -> Result<()> {
        let mut sources = self.device_sources()?;
        let removed = sources.iter().find(|source| source.id == id).cloned();
        sources.retain(|source| source.id != id);
        self.write_device_sources(&sources, None)?;
        let Some(gateway) = removed.as_ref().and_then(gateway) else {
            return Ok(());
        };
        let _writing = self.secrets_write();
        let deleted = self.inner.secrets.delete(&self.device_account(id, gateway));
        deleted.map_err(|e| Error::Invalid(format!("Couldn't forget the token: {e}.")))
    }

    fn device_account(&self, id: &str, gateway: &str) -> String {
        format!(
            "{}:device-source/{id}@{gateway}",
            self.inner.data_dir.display()
        )
    }

    fn write_device_sources(&self, sources: &[DeviceSource], renewed: Option<&str>) -> Result<()> {
        let json = serde_json::to_string(sources).map_err(|e| Error::Invalid(e.to_string()))?;
        self.inner.store.set_setting(KEY, &json)?;
        let end = self
            .devices()
            .set_sources(sources, renewed, &self.device_wiring());
        // A connection takes a moment to end; saving does not wait for it.
        std::thread::spawn(end);
        Ok(())
    }

    pub(crate) fn device_wiring(&self) -> Wiring {
        let inner = Arc::downgrade(&self.inner);
        let engine = move || inner.upgrade().map(|inner| Engine { inner });
        let tokens = engine.clone();
        Wiring {
            // No source is connected to while "Use devices" is off.
            may_connect: Arc::new(move || {
                engine().is_some_and(|engine| engine.settings().is_ok_and(|s| s.use_devices))
            }),
            token: Arc::new(move |id, gateway| {
                let engine = tokens().ok_or("Perihelion is closing.")?;
                let account = engine.device_account(id, gateway);
                let saved = engine.inner.secrets.get(&account);
                saved.map_err(|e| format!("The saved token could not be read: {e}."))
            }),
        }
    }

    /// "Test connection": reaches the machine or the gateway and checks what it
    /// has. `token` is one typed but not saved. Installs, starts and leases
    /// nothing. Blocks, until `cancel` is set at the latest.
    pub fn test_device_source(
        &self,
        source: DeviceSource,
        token: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<SourceState, String> {
        let source = source.validated()?;
        let devices = self.devices();
        let stops = devices.stops.load(Ordering::SeqCst);
        let wiring = self.device_wiring();
        if !(wiring.may_connect)() {
            return Err("Turn on Use devices first.".into());
        }
        match &source.kind {
            DeviceSourceKind::Ssh {
                target,
                port,
                identity_file,
            } => devices.test_ssh(
                &source.id,
                ssh::Target {
                    target: target.clone(),
                    port: *port,
                    identity_file: identity_file.clone(),
                },
                stops,
                cancel,
            ),
            DeviceSourceKind::Simlock { gateway_url, .. } => {
                let typed = token.map(str::trim).filter(|token| !token.is_empty());
                // The saved token is kept under its gateway, so no other one gets it.
                let saved = match typed {
                    Some(typed) => Some(typed.to_owned()),
                    None => (wiring.token)(&source.id, gateway_url)?,
                };
                let env = devices.env.get_or_init(Env::process);
                let token = pool::resolve_token(saved, env, gateway_url).ok_or_else(|| {
                    format!("Add an agent token for {} in Settings.", source.label)
                })?;
                pool::test(gateway_url, &source.label, &token)
            }
        }
    }
}

fn gateway(source: &DeviceSource) -> Option<&str> {
    match &source.kind {
        DeviceSourceKind::Simlock { gateway_url, .. } => Some(gateway_url),
        DeviceSourceKind::Ssh { .. } => None,
    }
}
