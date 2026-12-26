//! Where devices come from besides this computer. The local hub and every other
//! source are listed side by side, and one that fails does not hide the rest.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::{Device, DeviceSource, Devices, HubAccess, Listing, Platform, Tools, hub};

/// The source id of a device on this computer.
pub const LOCAL_SOURCE: &str = "";

/// One source of a [`Listing`] other than this computer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceListing {
    pub id: String,
    pub label: String,
    /// Why nothing of it is listed.
    pub error: Option<String>,
    /// Its devices are leased from a pool, and given back.
    pub pooled: bool,
    /// It was asked for its devices and has not answered yet.
    pub loading: bool,
    /// Problems reported while listing it.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceStatus {
    Starting,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformAvailability {
    pub platform: Platform,
    /// Why it can't be used there, `None` when it can.
    pub reason: Option<String>,
}

/// What Settings shows of a source. All empty until something connected to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceState {
    pub status: Option<SourceStatus>,
    pub platforms: Vec<PlatformAvailability>,
    /// The helpers installed there, or whose token the pool took.
    pub note: Option<String>,
}

/// A connected hub and the way to run the device tools beside it.
pub(super) struct Host {
    pub access: HubAccess,
    pub tools: Arc<dyn Tools>,
    pub android: bool,
    pub emulators: bool,
}

/// A source other than this computer. Everything here blocks.
pub(super) trait Remote: Send + Sync {
    fn label(&self) -> String;
    /// What it was made from.
    fn source(&self) -> Option<&DeviceSource> {
        None
    }
    /// Its devices are leased from a pool.
    fn pooled(&self) -> bool {
        false
    }
    /// It was removed: it never connects again.
    fn retire(&self) {}
    /// Connects if needed and lists. `progress` says what takes long.
    fn list(&self) -> Result<Listing, String>;
    /// The hub, once connected.
    fn access(&self) -> Option<HubAccess>;
    /// The device tools where the devices are, `None` when there are none.
    fn tools(&self) -> Option<Arc<dyn Tools>>;
    fn state(&self) -> SourceState;
    /// Cancels at once what runs, without waiting, and returns the rest of the end.
    fn begin_stop(&self) -> Box<dyn FnOnce() + Send>;

    fn host(&self) -> Result<Host, String> {
        let access = self.access();
        let (Some(access), Some(tools)) = (access, self.tools()) else {
            return Err(format!("{} is not connected. Reconnect it.", self.label()));
        };
        Ok(Host {
            access,
            tools,
            android: true,
            emulators: true,
        })
    }

    fn open(&self, device: &Device, cancel: &AtomicBool) -> Result<Device, String> {
        hub::open(&self.host()?, device, cancel)
    }

    fn shutdown(&self, device: &Device) -> Result<(), String> {
        hub::shutdown(&self.host()?, device)
    }
}

impl Devices {
    pub(super) fn remote(&self, id: &str) -> Result<Arc<dyn Remote>, String> {
        let remotes = super::lock(&self.remotes);
        remotes
            .iter()
            .find(|(other, _)| other == id)
            .map(|(_, remote)| remote.clone())
            .ok_or_else(|| "This device source was removed.".to_owned())
    }

    pub(super) fn remotes(&self) -> Vec<(String, Arc<dyn Remote>)> {
        super::lock(&self.remotes).clone()
    }

    /// Replaces the sources other than this computer. What is gone, or changed,
    /// ends: the returned part waits for it, and may run in the background.
    pub(super) fn set_remotes(
        &self,
        next: Vec<(String, Arc<dyn Remote>)>,
    ) -> impl FnOnce() + Send + use<> {
        let mut slot = super::lock(&self.remotes);
        let gone: Vec<_> = slot
            .iter()
            .filter(|(id, old)| {
                !next
                    .iter()
                    .any(|(other, new)| other == id && Arc::ptr_eq(old, new))
            })
            .map(|(_, remote)| {
                remote.retire();
                remote.begin_stop()
            })
            .collect();
        *slot = next;
        move || gone.into_iter().for_each(|end| end())
    }

    /// State of every source other than this computer, by id.
    pub fn source_states(&self) -> Vec<(String, SourceState)> {
        self.remotes()
            .into_iter()
            .map(|(id, remote)| (id, remote.state()))
            .collect()
    }

    /// The running hub of the source `id`, `None` when it is not connected.
    pub fn access_for(&self, id: &str) -> Option<HubAccess> {
        if id == LOCAL_SOURCE {
            return self.access();
        }
        self.remote(id).ok()?.access()
    }

    pub(super) fn host_of(&self, id: &str) -> Result<Host, String> {
        if id == LOCAL_SOURCE {
            return self.local_host();
        }
        self.remote(id)?.host()
    }

    pub(super) fn tools_of(&self, id: &str) -> Result<Arc<dyn Tools>, String> {
        if id == LOCAL_SOURCE {
            return Ok(self.local_tools());
        }
        self.remote(id)?
            .tools()
            .ok_or_else(|| "This device does not support that.".to_owned())
    }

    /// The sources other than this computer, as before they answer.
    pub fn sources(&self) -> Vec<SourceListing> {
        self.remotes()
            .into_iter()
            .map(|(id, remote)| SourceListing {
                id,
                label: remote.label(),
                pooled: remote.pooled(),
                loading: true,
                ..SourceListing::default()
            })
            .collect()
    }

    /// The devices of this computer. Starts the hub, so it downloads and starts
    /// programs: the caller asks the user first. With other sources, a failure is
    /// a warning beside theirs; alone, it is the panel's.
    pub fn list_local(&self, progress: &dyn Fn(&str)) -> Result<Listing, String> {
        let found = self.start(progress).and_then(|_| {
            progress("Finding devices…");
            self.list()
        });
        match found {
            Err(error) if !self.remotes().is_empty() => Ok(Listing {
                warnings: vec![format!("This machine: {error}")],
                ..Listing::default()
            }),
            found => found,
        }
    }

    /// The devices of the source `id`, or why it has none. Connects if needed.
    fn list_remote(&self, id: &str) -> Listing {
        let Ok(remote) = self.remote(id) else {
            return Listing::default();
        };
        let mut source = SourceListing {
            id: id.to_owned(),
            label: remote.label(),
            pooled: remote.pooled(),
            ..SourceListing::default()
        };
        let mut devices = Vec::new();
        match remote.list() {
            Ok(found) => {
                devices.extend(found.devices.into_iter().map(|device| Device {
                    source: id.to_owned(),
                    ..device
                }));
                source.warnings = found.warnings;
            }
            Err(error) => source.error = Some(error),
        }
        Listing {
            devices,
            sources: vec![source],
            ..Listing::default()
        }
    }

    /// Lists the source `id` on a thread of its own, so a slow one holds back no
    /// other, and hands what it answered to `then` for [`Listing::put`].
    pub fn list_in_background(
        self: &Arc<Self>,
        id: String,
        then: impl FnOnce(Listing) + Send + 'static,
    ) {
        let devices = self.clone();
        std::thread::spawn(move || {
            then(if id == LOCAL_SOURCE {
                devices.list_local(&|_| {}).unwrap_or_else(|error| Listing {
                    warnings: vec![format!("This machine: {error}")],
                    ..Listing::default()
                })
            } else {
                devices.list_remote(&id)
            });
        });
    }

    /// Every source listed, side by side. The panel takes them one by one.
    #[cfg(test)]
    pub(super) fn list_all(
        &self,
        progress: &dyn Fn(&str),
    ) -> Result<(super::HostReport, Listing), String> {
        let mut listing = Listing::default();
        listing.expect(self.sources());
        std::thread::scope(|scope| {
            let others: Vec<_> = listing
                .sources
                .iter()
                .map(|source| {
                    let id = source.id.clone();
                    (id.clone(), scope.spawn(move || self.list_remote(&id)))
                })
                .collect();
            listing.put(LOCAL_SOURCE, self.list_local(progress)?);
            for (id, found) in others {
                listing.put(&id, found.join().unwrap());
            }
            Ok((self.report(), listing))
        })
    }
}

impl Listing {
    /// Starts another round: `sources` are what there is now. Their devices stay
    /// until they answer again.
    pub fn expect(&mut self, sources: Vec<SourceListing>) {
        self.devices.retain(|device| {
            device.source == LOCAL_SOURCE || sources.iter().any(|s| s.id == device.source)
        });
        self.sources = sources;
    }

    /// Puts what the source `id` answered in place of what it had.
    pub fn put(&mut self, id: &str, found: Listing) {
        // It was removed since it was asked.
        if id != LOCAL_SOURCE && !self.sources.iter().any(|source| source.id == id) {
            return;
        }
        self.devices.retain(|device| device.source != id);
        self.devices.extend(found.devices);
        if id == LOCAL_SOURCE {
            self.warnings = found.warnings;
        } else if let Some(at) = self.sources.iter().position(|source| source.id == id) {
            match found.sources.into_iter().next() {
                Some(source) => self.sources[at] = source,
                None => drop(self.sources.remove(at)),
            }
        }
        // This computer first, then the sources as they were added.
        let sources = &self.sources;
        self.devices.sort_by_key(|device| {
            sources
                .iter()
                .position(|source| source.id == device.source)
                .map_or(0, |at| at + 1)
        });
    }

    /// The warnings of this computer and, named, of each source.
    pub fn all_warnings(&self) -> impl Iterator<Item = String> {
        let named = self.sources.iter().flat_map(|source| {
            let label = &source.label;
            source
                .warnings
                .iter()
                .map(move |warning| format!("{label}: {warning}"))
        });
        self.warnings.iter().cloned().chain(named)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::Env;
    use super::*;

    struct Fake {
        label: &'static str,
        found: Result<&'static str, &'static str>,
        stopped: Arc<AtomicUsize>,
    }

    impl Remote for Fake {
        fn label(&self) -> String {
            self.label.to_owned()
        }

        fn list(&self) -> Result<Listing, String> {
            let id = self.found?;
            Ok(Listing {
                devices: vec![Device {
                    id: id.into(),
                    name: id.into(),
                    version: "iOS 27.0".into(),
                    platform: Platform::Ios,
                    booted: true,
                    physical: false,
                    source: String::new(),
                }],
                warnings: vec!["careful".into()],
                sources: Vec::new(),
            })
        }

        fn access(&self) -> Option<HubAccess> {
            None
        }

        fn tools(&self) -> Option<Arc<dyn Tools>> {
            None
        }

        fn state(&self) -> SourceState {
            SourceState::default()
        }

        fn begin_stop(&self) -> Box<dyn FnOnce() + Send> {
            let stopped = self.stopped.clone();
            Box::new(move || {
                stopped.fetch_add(1, Ordering::SeqCst);
            })
        }
    }

    #[test]
    fn a_source_that_fails_does_not_hide_the_others() {
        let dir = tempfile::tempdir().unwrap();
        // No Node.js here, so this computer's hub can't start either.
        let devices = Devices::with_env(dir.path(), Env::default());
        let stopped = Arc::new(AtomicUsize::new(0));
        let remote = |label: &'static str, found| {
            let remote: Arc<dyn Remote> = Arc::new(Fake {
                label,
                found,
                stopped: stopped.clone(),
            });
            (label.to_owned(), remote)
        };
        devices.set_remotes(vec![remote("mini", Ok("AAA")), remote("pool", Err("gone"))])();
        let (_, listing) = devices.list_all(&|_| {}).unwrap();
        assert_eq!(listing.devices.len(), 1);
        assert_eq!(listing.devices[0].source, "mini");
        let warnings: Vec<_> = listing.all_warnings().collect();
        assert!(warnings[0].starts_with("This machine: "));
        assert_eq!(warnings[1], "mini: careful");
        let errors: Vec<_> = listing.sources.iter().map(|s| s.error.as_deref()).collect();
        assert_eq!(errors, [None, Some("gone")]);
        // What a removed source answers late adds nothing.
        let mut without = listing.clone();
        without.expect(Vec::new());
        assert!(without.devices.is_empty());
        without.put("mini", listing.clone());
        assert!(without.devices.is_empty());
        assert_eq!(devices.access_for("mini"), None);
        assert!(devices.open(&listing.devices[0]).is_err());

        // A removed source ends; one that stays is left alone.
        let kept = devices.remotes().remove(0);
        devices.set_remotes(vec![kept])();
        assert_eq!(stopped.load(Ordering::SeqCst), 1);
        devices.stop();
        assert_eq!(stopped.load(Ordering::SeqCst), 2);
        assert_eq!(
            devices.shutdown(&Device {
                source: "pool".into(),
                ..listing.devices[0].clone()
            }),
            Err("This device source was removed.".into())
        );
    }

    #[test]
    fn alone_the_local_failure_is_the_listing_s() {
        let dir = tempfile::tempdir().unwrap();
        let devices = Devices::with_env(dir.path(), Env::default());
        assert!(devices.list_all(&|_| {}).unwrap_err().contains("Node.js"));
    }
}
