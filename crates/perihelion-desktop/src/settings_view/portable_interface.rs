//! The newer interface preferences a preset carries. An older preset has none
//! and leaves them as they are.

use perihelion_engine::{AppSettings, TimeFormat};
use serde::{Deserialize, Serialize};

macro_rules! portable {
    ($($field:ident: $type:ty => $label:literal, $show:expr;)+) => {
        #[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
        #[serde(default, deny_unknown_fields)]
        pub(super) struct Interface {
            $($field: $type,)+
        }

        impl Default for Interface {
            fn default() -> Self {
                Self::from_settings(&AppSettings::default())
            }
        }

        impl Interface {
            pub(super) fn from_settings(settings: &AppSettings) -> Self {
                Self {
                    $($field: settings.$field.clone(),)+
                }
            }

            pub(super) fn apply(&self, settings: &mut AppSettings) {
                $(settings.$field = self.$field.clone();)+
            }

            /// One line for each preference `self` would change.
            pub(super) fn changes(&self, before: &Self) -> Vec<String> {
                let mut rows = Vec::new();
                $(if before.$field != self.$field {
                    let show: fn(&$type) -> String = $show;
                    rows.push(format!(
                        "{}: {} → {}",
                        $label,
                        show(&before.$field),
                        show(&self.$field)
                    ));
                })+
                rows
            }
        }
    };
}

portable! {
    time_format: TimeFormat => "Time format", |v| v.label().to_owned();
}
