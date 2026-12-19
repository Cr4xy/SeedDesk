//! Public NetworkMonitor descriptions; unknown is never silently offline.
use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "network_monitor";
pub const INTERFACE: &str = "org.freedesktop.portal.NetworkMonitor";
pub const VERSION: u32 = 2;
pub const RELAY_VERSION: u32 = 1;

pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.NetworkMonitor">
 <property name="version" type="u" access="read"/>
 <method name="GetAvailable"><arg name="available" type="b" direction="out"/></method>
 <method name="GetMetered"><arg name="metered" type="b" direction="out"/></method>
 <method name="GetConnectivity"><arg name="connectivity" type="u" direction="out"/></method>
 <signal name="changed"/>
</interface>"#;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscribe {
    pub service: String,
    pub version: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub available: Option<bool>,
    pub metered: Option<bool>,
    pub connectivity: Option<u32>,
}

impl Snapshot {
    pub fn from_facts(
        service: bool,
        available: Option<bool>,
        metered: Option<bool>,
        connectivity: Option<u32>,
    ) -> Self {
        if !service {
            Self::default()
        } else {
            Self {
                available,
                metered,
                connectivity,
            }
        }
    }

    pub fn valid(self) -> bool {
        self.connectivity
            .is_none_or(|value| (1..=4).contains(&value))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub version: u32,
    pub snapshot: Snapshot,
}
