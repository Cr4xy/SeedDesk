//! App-facing DTOs only. The generation owns validation and hardware policy.
use seeddesk_app_services::desktop_service::NoAnswer;
use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "tablet_devices";
pub const VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub output: Option<Output>,
    pub active_area: Option<Area>,
    pub preserve_aspect: Option<bool>,
    pub pressure_curve: Option<Pressure>,
    pub buttons: Option<Vec<Button>>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Output {
    #[default]
    Automatic,
    Desktop,
    Display {
        name: String,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pressure {
    pub gamma: f64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Button {
    pub from: u32,
    pub to: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub device: u64,
    pub name: String,
    pub size_mm: Option<Point>,
    pub association: String,
    pub defaults: Settings,
    pub current: Settings,
    pub configured: Settings,
    pub problem: Option<String>,
    #[serde(default)]
    pub problem_code: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    pub device: u64,
    pub tool: u64,
    pub kind: String,
    pub hardware_serial: u64,
    pub hardware_id: u64,
    pub unique: bool,
    pub capabilities: Capabilities,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub pressure: bool,
    pub distance: bool,
    pub tilt: bool,
    pub rotation: bool,
    pub slider: bool,
    pub wheel: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Applied,
    StaleInventory,
    UnsupportedSetting,
    InvalidConfiguration,
    DeviceRemoved,
    ApplyFailed,
    RollbackFailed,
    Busy,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Inventory {
    pub serial: u64,
    pub devices: Vec<Device>,
    pub tools: Vec<Tool>,
    pub outputs: Vec<String>,
    pub truncated: bool,
    pub outcome: Option<Outcome>,
    pub notice: Option<String>,
    #[serde(default)]
    pub notice_code: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Refused(String),
    Unanswered,
    Unreachable,
    Incompatible,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        serial: u64,
        device: u64,
        settings: Settings,
    },
    Reset {
        service: String,
        version: u32,
        serial: u64,
        device: u64,
    },
}
impl Request {
    pub fn query() -> Self {
        Self::Query {
            service: SERVICE.into(),
            version: VERSION,
        }
    }
    pub fn set(serial: u64, device: u64, settings: Settings) -> Self {
        Self::Set {
            service: SERVICE.into(),
            version: VERSION,
            serial,
            device,
            settings,
        }
    }
    pub fn reset(serial: u64, device: u64) -> Self {
        Self::Reset {
            service: SERVICE.into(),
            version: VERSION,
            serial,
            device,
        }
    }
    /// Called on the Settings actor/owned worker, never on a frame callback.
    pub fn run(&self) -> Result<Inventory, Failure> {
        self.call(relay)
    }
    pub fn call(
        &self,
        relay: impl FnOnce(&[u8]) -> Result<Vec<u8>, NoAnswer>,
    ) -> Result<Inventory, Failure> {
        let body = serde_json::to_vec(self).map_err(|_| Failure::Incompatible)?;
        let answer = relay(&body).map_err(|failure| match failure {
            NoAnswer::StillWorking(_) => Failure::Unanswered,
            NoAnswer::Unreachable(_) => Failure::Unreachable,
        })?;
        match serde_json::from_slice::<Reply>(&answer).map_err(|_| Failure::Incompatible)? {
            Reply::Devices {
                version: VERSION,
                inventory,
            } => Ok(inventory),
            Reply::Unavailable {
                version: VERSION,
                reason,
            } => Err(Failure::Refused(reason)),
            _ => Err(Failure::Incompatible),
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Devices {
        version: u32,
        #[serde(flatten)]
        inventory: Inventory,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}
#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}
#[cfg(test)]
fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live tablet service".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tablet_dtos_roundtrip_the_generation_shape_and_exact_request() {
        assert_eq!(
            serde_json::to_string(&Request::query()).unwrap(),
            r#"{"operation":"query","service":"tablet_devices","version":1}"#
        );
        let request = Request::set(
            3,
            7,
            Settings {
                output: Some(Output::Display {
                    name: "DP-1".into(),
                }),
                pressure_curve: Some(Pressure { gamma: 0.8 }),
                ..Settings::default()
            },
        );
        let body = serde_json::to_vec(&request).unwrap();
        assert_eq!(serde_json::from_slice::<Request>(&body).unwrap(), request);
        let inventory = Inventory {
            serial: 4,
            outcome: Some(Outcome::RollbackFailed),
            notice: Some("not confirmed".into()),
            ..Inventory::default()
        };
        let answer = serde_json::to_vec(&Reply::Devices {
            version: VERSION,
            inventory: inventory.clone(),
        })
        .unwrap();
        assert_eq!(Request::query().call(|_| Ok(answer)).unwrap(), inventory);
    }
    #[test]
    fn an_unknown_reply_and_no_answer_never_confirm_settings() {
        assert_eq!(
            Request::query().call(|_| Ok(b"{}".to_vec())),
            Err(Failure::Incompatible)
        );
        assert_eq!(
            Request::query().call(|_| Err(NoAnswer::StillWorking("busy".into()))),
            Err(Failure::Unanswered)
        );
    }
}
