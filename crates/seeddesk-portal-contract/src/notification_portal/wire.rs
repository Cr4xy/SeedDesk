//! Descriptor-free native relay frames. Shape is never authentication: the
//! generation must admit the exact helper peer, launch and delegated caller.
//! Use decode at transport boundaries, including the actual descriptor count.

use std::io::{self, Write};

use anyhow::{anyhow, ensure, Result};
use seeddesk_core::{
    desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES, process_facts::ProcessReference,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use super::{validate_id, Action, Notification};

pub const SERVICE: &str = "notification_portal";
pub const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteIdentity {
    pub service_instance: String,
    pub sender: String,
    pub caller: ProcessReference,
}

impl RouteIdentity {
    pub fn validate(&self) -> Result<()> {
        validate_instance(&self.service_instance)?;
        ensure!(
            self.sender.len() <= 255
                && self.sender.starts_with(':')
                && self.sender[1..].contains('.')
                && self.sender[1..].split('.').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                }),
            "invalid notification route"
        );
        ensure!(
            self.caller.pid > 0 && self.caller.start_ticks > 0,
            "invalid notification caller"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub service: String,
    pub version: u32,
    pub operation: Operation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Add {
        route: RouteIdentity,
        notification: Notification,
    },
    Remove {
        route: RouteIdentity,
        id: String,
    },
    /// The generation validates this nondelegated watch against an Add's
    /// already authenticated helper birth, launch and adapter incarnation.
    Watch {
        service_instance: String,
    },
}

impl Request {
    pub fn new(operation: Operation) -> Self {
        Self {
            service: SERVICE.into(),
            version: VERSION,
            operation,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.service == SERVICE && self.version == VERSION,
            "unsupported notification request"
        );
        match &self.operation {
            Operation::Add {
                route,
                notification,
            } => {
                route.validate()?;
                notification.validate()
            }
            Operation::Remove { route, id } => {
                route.validate()?;
                validate_id(id)
            }
            Operation::Watch { service_instance } => validate_instance(service_instance),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        encode(self)
    }

    pub fn decode(bytes: &[u8], attached_fd_count: usize) -> Result<Self> {
        let value: Self = decode(bytes, attached_fd_count)?;
        value.validate()?;
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Applied,
    Denied,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub version: u32,
    pub result: Outcome,
}

impl Reply {
    pub fn new(result: Outcome) -> Self {
        Self {
            version: VERSION,
            result,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.version == VERSION, "unsupported notification reply");
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        encode(self)
    }

    pub fn decode(bytes: &[u8], attached_fd_count: usize) -> Result<Self> {
        let value: Self = decode(bytes, attached_fd_count)?;
        value.validate()?;
        Ok(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum WatchFrame {
    Ready {
        service_instance: String,
    },
    /// Already authorized by the server for the exact committed notification
    /// revision. A matching watch alone grants no right to construct this.
    Action {
        /// One generation-authorized operation, revalidated natively before
        /// delivery. Shape, a watch and this correlation string grant nothing.
        dispatch: String,
        route: RouteIdentity,
        id: String,
        action: Action,
    },
}

impl WatchFrame {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Ready { service_instance } => validate_instance(service_instance),
            Self::Action {
                dispatch,
                route,
                id,
                action,
            } => {
                seeddesk_core::application_activation::validate_operation(dispatch)?;
                route.validate()?;
                validate_id(id)?;
                action.validate()
            }
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        encode(self)
    }

    pub fn decode(bytes: &[u8], attached_fd_count: usize) -> Result<Self> {
        let value: Self = decode(bytes, attached_fd_count)?;
        value.validate()?;
        Ok(value)
    }
}

fn validate_instance(instance: &str) -> Result<()> {
    ensure!(
        instance.len() == 32
            && instance
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "invalid notification service instance"
    );
    Ok(())
}

fn decode<T: DeserializeOwned>(bytes: &[u8], attached_fd_count: usize) -> Result<T> {
    ensure!(
        attached_fd_count == 0,
        "notification relay accepts no descriptors"
    );
    ensure!(
        bytes.len() <= MAX_DESKTOP_SERVICE_MESSAGE_BYTES,
        "notification frame exceeds its bound"
    );
    serde_json::from_slice(bytes).map_err(|_| anyhow!("invalid notification frame"))
}

struct BoundedBytes(Vec<u8>);

impl Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_DESKTOP_SERVICE_MESSAGE_BYTES - self.0.len() {
            return Err(io::Error::other("notification frame exceeds its bound"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = BoundedBytes(Vec::new());
    serde_json::to_writer(&mut bytes, value).map_err(|_| anyhow!("invalid notification frame"))?;
    Ok(bytes.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::{
        dbus::owned_value::OwnedValue,
        dbus::{Message, Value},
    };
    use serde_json::json;

    fn route() -> RouteIdentity {
        RouteIdentity {
            service_instance: "0123456789abcdef0123456789abcdef".into(),
            sender: ":1.9".into(),
            caller: ProcessReference {
                pid: 91,
                start_ticks: 18,
            },
        }
    }

    fn notice() -> Notification {
        super::super::parse_add(
            &Message::call(
                "test",
                super::super::PATH,
                super::super::INTERFACE,
                "AddNotification",
            )
            .with_body(vec![
                Value::Str("opaque/id".into()),
                Value::Array {
                    element: "{sv}".into(),
                    items: vec![],
                },
            ]),
            0,
        )
        .unwrap()
    }

    fn action(target: Option<Value>) -> Action {
        Action {
            name: "selected".into(),
            target: target.map(|value| OwnedValue::from_value(&value).unwrap()),
        }
    }

    #[test]
    fn notification_wire_roundtrips_typed_empty_and_absent_targets() {
        let values = [
            None,
            Some(Value::Uint64(u64::MAX)),
            Some(Value::Array {
                element: "s".into(),
                items: vec![],
            }),
            Some(Value::Array {
                element: "u".into(),
                items: vec![],
            }),
            Some(Value::Variant(Box::new(Value::Str("hello".into())))),
        ];
        for target in values {
            let action = action(target);
            let frame = WatchFrame::Action {
                dispatch: "123456789abcdef0123456789abcdef0".into(),
                route: route(),
                id: "opaque/id".into(),
                action: action.clone(),
            };
            assert_eq!(
                WatchFrame::decode(&frame.encode().unwrap(), 0).unwrap(),
                frame
            );
        }
        for operation in [
            Operation::Add {
                route: route(),
                notification: notice(),
            },
            Operation::Remove {
                route: route(),
                id: "".into(),
            },
            Operation::Watch {
                service_instance: route().service_instance,
            },
        ] {
            let request = Request::new(operation);
            assert_eq!(
                Request::decode(&request.encode().unwrap(), 0).unwrap(),
                request
            );
        }
        let ready = WatchFrame::Ready {
            service_instance: route().service_instance,
        };
        assert_eq!(
            WatchFrame::decode(&ready.encode().unwrap(), 0).unwrap(),
            ready
        );
    }

    #[test]
    fn notification_wire_refuses_unknown_fields_versions_and_route_claims() {
        let valid = serde_json::to_value(Request::new(Operation::Remove {
            route: route(),
            id: "id".into(),
        }))
        .unwrap();
        let mut bad = vec![];
        for (field, value) in [
            ("application", json!("spoof")),
            ("service", json!("other")),
            ("version", json!(2)),
        ] {
            let mut request = valid.clone();
            request[field] = value;
            bad.push(request);
        }
        for (field, value) in [
            ("sender", json!("org.example.App")),
            (
                "service_instance",
                json!("ABCDEF0123456789abcdef0123456789ab"),
            ),
            ("extra", json!(true)),
        ] {
            let mut request = valid.clone();
            request["operation"]["route"][field] = value;
            bad.push(request);
        }
        for field in ["pid", "start_ticks"] {
            let mut request = valid.clone();
            request["operation"]["route"]["caller"][field] = json!(0);
            bad.push(request);
        }
        let mut request = valid.clone();
        request["operation"]["principal"] = json!("spoof");
        bad.push(request);
        let mut request = valid;
        request["operation"]["id"] = json!("a".repeat(super::super::MAX_ID_BYTES + 1));
        bad.push(request);
        for request in bad {
            assert!(Request::decode(&serde_json::to_vec(&request).unwrap(), 0).is_err());
        }
        let watch = json!({"service":SERVICE,"version":VERSION,"operation":{"kind":"watch","service_instance":route().service_instance,"caller":{"pid":91,"start_ticks":18}}});
        assert!(Request::decode(&serde_json::to_vec(&watch).unwrap(), 0).is_err());
    }

    #[test]
    fn notification_wire_bounds_raw_frames_and_forbids_all_descriptors() {
        let request = Request::new(Operation::Add {
            route: route(),
            notification: notice(),
        });
        let bytes = request.encode().unwrap();
        assert!(Request::decode(&bytes, 1).is_err());
        let mut padded = bytes;
        padded.resize(MAX_DESKTOP_SERVICE_MESSAGE_BYTES + 1, b' ');
        assert!(Request::decode(&padded, 0).is_err());
        assert!(Reply::decode(&padded, 0).is_err());
        assert!(WatchFrame::decode(&padded, 0).is_err());
        assert!(Reply::decode(&Reply::new(Outcome::Applied).encode().unwrap(), 1).is_err());
        let frame = WatchFrame::Ready {
            service_instance: route().service_instance,
        };
        assert!(WatchFrame::decode(&frame.encode().unwrap(), 1).is_err());
        assert!(encode(&"x".repeat(MAX_DESKTOP_SERVICE_MESSAGE_BYTES)).is_err());
    }

    #[test]
    fn notification_wire_revalidates_nested_notifications_and_actions() {
        let request = Request::new(Operation::Add {
            route: route(),
            notification: notice(),
        });
        let mut data = serde_json::to_value(request).unwrap();
        data["operation"]["notification"]["presentation"]["title"] = json!("bad\ntext");
        assert!(Request::decode(&serde_json::to_vec(&data).unwrap(), 0).is_err());
        let frame = WatchFrame::Action {
            dispatch: "123456789abcdef0123456789abcdef0".into(),
            route: route(),
            id: "id".into(),
            action: action(None),
        };
        let valid = serde_json::to_value(frame).unwrap();
        for target in [
            json!({"UnixFd":0}),
            json!({"Array":["h",[]]}),
            json!({"Str":"x".repeat(17 * 1024)}),
            json!({"Bytes":vec![255;5000]}),
        ] {
            let mut data = valid.clone();
            data["action"]["target"] = target;
            assert!(WatchFrame::decode(&serde_json::to_vec(&data).unwrap(), 0).is_err());
        }
        for (field, value) in [
            ("name", json!("bad\naction")),
            ("name", json!("")),
            ("activation_token", json!("spoof")),
        ] {
            let mut data = valid.clone();
            data["action"][field] = value;
            assert!(WatchFrame::decode(&serde_json::to_vec(&data).unwrap(), 0).is_err());
        }
        let mut data = valid;
        data["id"] = json!("a\u{0}b");
        assert!(WatchFrame::decode(&serde_json::to_vec(&data).unwrap(), 0).is_err());
    }

    #[test]
    fn notification_wire_reply_outcomes_are_fixed_and_strict() {
        for outcome in [Outcome::Applied, Outcome::Denied, Outcome::Failed] {
            let reply = Reply::new(outcome);
            assert_eq!(Reply::decode(&reply.encode().unwrap(), 0).unwrap(), reply);
        }
        for data in [
            json!({"version":2,"result":"applied"}),
            json!({"version":1,"result":"unknown"}),
            json!({"version":1,"result":"failed","detail":"private text"}),
        ] {
            assert!(Reply::decode(&serde_json::to_vec(&data).unwrap(), 0).is_err());
        }
    }
}
