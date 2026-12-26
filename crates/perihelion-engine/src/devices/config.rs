//! The device sources the user added, kept beside the settings and never part
//! of an export. Nothing connects to one before it is saved here.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{Devices, SourceState, ssh};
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
        }
        Ok(self)
    }
}

impl Devices {
    /// Makes the sources `next` the ones listed. One that did not change keeps
    /// its connection. The returned part ends the rest.
    pub(crate) fn set_sources(
        &self,
        next: &[DeviceSource],
        may_connect: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> impl FnOnce() + Send + use<> {
        let old = self.remotes();
        let next = next
            .iter()
            .map(|source| {
                let kept = old
                    .iter()
                    .find(|(id, remote)| *id == source.id && remote.source() == Some(source));
                let remote = match kept {
                    Some((_, remote)) => remote.clone(),
                    None => self.remote_for(source.clone(), may_connect.clone()),
                };
                (source.id.clone(), remote)
            })
            .collect();
        self.set_remotes(next)
    }

    fn remote_for(
        &self,
        source: DeviceSource,
        may_connect: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Arc<dyn super::sources::Remote> {
        let closed = self.closed.clone();
        let may_connect =
            Arc::new(move || !closed.load(std::sync::atomic::Ordering::SeqCst) && may_connect());
        match source.kind {
            DeviceSourceKind::Ssh { .. } => {
                Arc::new(ssh::Ssh::new(source, self.env.clone(), may_connect))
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

    /// Adds `source`, or replaces the one with its id.
    pub fn save_device_source(&self, source: DeviceSource) -> Result<()> {
        let source = source.validated().map_err(Error::Invalid)?;
        let mut sources = self.device_sources()?;
        match sources.iter_mut().find(|other| other.id == source.id) {
            Some(other) => *other = source,
            None => sources.push(source),
        }
        self.write_device_sources(&sources)
    }

    pub fn remove_device_source(&self, id: &str) -> Result<()> {
        let mut sources = self.device_sources()?;
        sources.retain(|source| source.id != id);
        self.write_device_sources(&sources)
    }

    fn write_device_sources(&self, sources: &[DeviceSource]) -> Result<()> {
        let json = serde_json::to_string(sources).map_err(|e| Error::Invalid(e.to_string()))?;
        self.inner.store.set_setting(KEY, &json)?;
        let end = self
            .devices()
            .set_sources(sources, self.may_connect_devices());
        // A connection takes a moment to end; saving does not wait for it.
        std::thread::spawn(end);
        Ok(())
    }

    /// No source is connected to while "Use devices" is off.
    pub(crate) fn may_connect_devices(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let inner = Arc::downgrade(&self.inner);
        Arc::new(move || {
            inner
                .upgrade()
                .is_some_and(|inner| Engine { inner }.settings().is_ok_and(|s| s.use_devices))
        })
    }

    /// "Test connection": reaches the machine and checks what it has. Installs
    /// and starts nothing. Blocks.
    pub fn test_device_source(&self, source: DeviceSource) -> Result<SourceState, String> {
        let source = source.validated()?;
        if !self.may_connect_devices()() {
            return Err("Turn on Use devices first.".into());
        }
        let devices = self.devices();
        match source.kind {
            DeviceSourceKind::Ssh {
                target,
                port,
                identity_file,
            } => ssh::test(
                ssh::Target {
                    target,
                    port,
                    identity_file,
                },
                devices.env.clone(),
            ),
        }
    }
}
