//! When Perihelion may run work nobody is waiting for: fetching, watching pull
//! requests and checking providers. A profile sets the intervals and what
//! pauses them; the advanced choices override it one by one.

use std::process::Command;

use crate::settings::{AppSettings, PowerProfile};

/// The profile with the advanced choices applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Background {
    /// Seconds between `git fetch` runs; 0 never.
    pub git_fetch_secs: u32,
    /// Seconds between looks for installed agent CLIs; 0 never.
    pub provider_health_secs: u32,
    pub pause_when_locked: bool,
    pub pause_when_low_power: bool,
    pub pause_when_on_battery: bool,
}

/// What is known about the computer's power and screen. Unknown is `false`,
/// so nothing pauses on a system that cannot be asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostPower {
    pub locked: bool,
    pub low_power: bool,
    pub on_battery: bool,
}

impl Background {
    pub const fn preset(profile: PowerProfile) -> Self {
        let (git_fetch_secs, provider_health_secs, low_power, battery) = match profile {
            PowerProfile::Performance => (15, 60, false, false),
            PowerProfile::Balanced => (30, 5 * 60, true, false),
            PowerProfile::BatterySaver => (0, 15 * 60, true, true),
        };
        Self {
            git_fetch_secs,
            provider_health_secs,
            pause_when_locked: true,
            pause_when_low_power: low_power,
            pause_when_on_battery: battery,
        }
    }

    pub fn of(settings: &AppSettings) -> Self {
        let preset = Self::preset(settings.power_profile);
        Self {
            git_fetch_secs: settings.auto_fetch_secs.unwrap_or(preset.git_fetch_secs),
            provider_health_secs: settings
                .provider_health_secs
                .unwrap_or(preset.provider_health_secs),
            pause_when_locked: settings
                .pause_when_locked
                .unwrap_or(preset.pause_when_locked),
            pause_when_low_power: settings
                .pause_when_low_power
                .unwrap_or(preset.pause_when_low_power),
            pause_when_on_battery: settings
                .pause_when_on_battery
                .unwrap_or(preset.pause_when_on_battery),
        }
    }

    /// Whether the host's state lets background work run.
    pub fn allows(&self, host: HostPower) -> bool {
        !((self.pause_when_locked && host.locked)
            || (self.pause_when_low_power && host.low_power)
            || (self.pause_when_on_battery && host.on_battery))
    }
}

impl AppSettings {
    /// Takes `profile` as it is: the advanced choices are dropped.
    pub fn set_power_profile(&mut self, profile: PowerProfile) {
        self.power_profile = profile;
        self.auto_fetch_secs = None;
        self.provider_health_secs = None;
        self.pause_when_locked = None;
        self.pause_when_low_power = None;
        self.pause_when_on_battery = None;
    }

    /// Whether an advanced choice differs from the profile.
    pub fn has_custom_background(&self) -> bool {
        Background::of(self) != Background::preset(self.power_profile)
    }
}

/// Asks the operating system now. It runs small commands, so call it off the
/// UI thread.
pub fn host_power() -> HostPower {
    if cfg!(target_os = "macos") {
        let battery = output("/usr/bin/pmset", &["-g", "batt"]);
        let custom = output("/usr/bin/pmset", &["-g"]);
        let session = output("/usr/sbin/ioreg", &["-n", "Root", "-d1"]);
        mac_power(&battery, &custom, &session)
    } else if cfg!(target_os = "linux") {
        linux_power()
    } else {
        HostPower::default()
    }
}

fn output(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

fn mac_power(battery: &str, settings: &str, session: &str) -> HostPower {
    HostPower {
        locked: session.contains("\"CGSSessionScreenIsLocked\"=Yes"),
        low_power: settings.lines().any(|line| {
            let mut words = line.split_whitespace();
            matches!(words.next(), Some("lowpowermode" | "powermode")) && words.next() == Some("1")
        }),
        on_battery: battery.contains("Now drawing from 'Battery Power'"),
    }
}

fn linux_power() -> HostPower {
    let read = |path: std::path::PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let supplies = std::fs::read_dir("/sys/class/power_supply")
        .into_iter()
        .flatten()
        .flatten();
    let on_battery = supplies.into_iter().any(|entry| {
        let dir = entry.path();
        read(dir.join("type")).trim() == "Battery"
            && read(dir.join("scope")).trim() != "Device"
            && read(dir.join("status")).trim() == "Discharging"
    });
    let low_power = read("/sys/firmware/acpi/platform_profile".into()).trim() == "low-power";
    let locked = std::env::var("XDG_SESSION_ID").is_ok_and(|id| {
        output(
            "loginctl",
            &["show-session", &id, "-p", "LockedHint", "--value"],
        )
        .trim()
            == "yes"
    });
    HostPower {
        locked,
        low_power,
        on_battery,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_pause_as_named_and_advanced_choices_override_them() {
        let mut settings = AppSettings::default();
        assert_eq!(
            Background::of(&settings),
            Background::preset(PowerProfile::Balanced)
        );
        assert!(!settings.has_custom_background());
        let battery = HostPower {
            on_battery: true,
            ..Default::default()
        };
        let low = HostPower {
            low_power: true,
            ..Default::default()
        };
        assert!(Background::of(&settings).allows(battery));
        assert!(!Background::of(&settings).allows(low));
        settings.set_power_profile(PowerProfile::Performance);
        assert!(Background::of(&settings).allows(low));
        settings.pause_when_on_battery = Some(true);
        settings.auto_fetch_secs = Some(0);
        assert!(settings.has_custom_background());
        assert!(!Background::of(&settings).allows(battery));
        assert_eq!(Background::of(&settings).git_fetch_secs, 0);
        settings.set_power_profile(PowerProfile::BatterySaver);
        assert!(!settings.has_custom_background());
        assert!(!Background::of(&settings).allows(battery));
        // Saved before the override existed: the number stays the choice.
        let old: AppSettings =
            serde_json::from_str(r#"{"auto_fetch_secs":60,"power_profile":"balanced"}"#).unwrap();
        assert_eq!(Background::of(&old).git_fetch_secs, 60);
    }

    #[test]
    fn macos_reports_are_read() {
        let locked = "  \"IOConsoleUsers\" = ({\"CGSSessionScreenIsLocked\"=Yes})";
        assert_eq!(
            mac_power(
                "Now drawing from 'Battery Power'\n",
                " lowpowermode         1\n",
                locked
            ),
            HostPower {
                locked: true,
                low_power: true,
                on_battery: true
            }
        );
        assert_eq!(
            mac_power("Now drawing from 'AC Power'\n", " lowpowermode 0\n", ""),
            HostPower::default()
        );
    }
}
