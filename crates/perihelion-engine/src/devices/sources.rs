//! Where devices come from besides this computer. The local hub and every other
//! source are listed side by side, and one that fails does not hide the rest.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::{Device, DeviceSource, Devices, HostReport, HubAccess, Listing, Platform, Tools, hub};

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

    /// The devices of every source. Starts the local hub and connects the other
    /// sources side by side, so it downloads and starts programs: the caller
    /// asks the user first.
    pub fn list_all(&self, progress: &dyn Fn(&str)) -> Result<(HostReport, Listing), String> {
        let remotes = self.remotes();
        std::thread::scope(|scope| {
            let others: Vec<_> = remotes
                .iter()
                .map(|(id, remote)| (id, remote, scope.spawn(move || remote.list())))
                .collect();
            let local = self.start(progress).and_then(|_| {
                progress("Finding devices…");
                self.list()
            });
            let report = self.report();
            // Alone, this computer's failure is the panel's.
            if others.is_empty() {
                return Ok((report, local?));
            }
            let mut listing = match local {
                Ok(listing) => listing,
                Err(error) => Listing {
                    warnings: vec![format!("This machine: {error}")],
                    ..Listing::default()
                },
            };
            for (id, remote, found) in others {
                let found = found
                    .join()
                    .unwrap_or_else(|_| Err("Listing its devices failed.".into()));
                let mut source = SourceListing {
                    id: id.clone(),
                    label: remote.label(),
                    error: None,
                    pooled: remote.pooled(),
                };
                match found {
                    Ok(found) => {
                        listing
                            .devices
                            .extend(found.devices.into_iter().map(|device| Device {
                                source: id.clone(),
                                ..device
                            }));
                        let label = &source.label;
                        listing.warnings.extend(
                            found
                                .warnings
                                .into_iter()
                                .map(|warning| format!("{label}: {warning}")),
                        );
                    }
                    Err(error) => source.error = Some(error),
                }
                listing.sources.push(source);
            }
            Ok((report, listing))
        })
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
        assert!(listing.warnings[0].starts_with("This machine: "));
        assert_eq!(listing.warnings[1], "mini: careful");
        let errors: Vec<_> = listing.sources.iter().map(|s| s.error.as_deref()).collect();
        assert_eq!(errors, [None, Some("gone")]);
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
