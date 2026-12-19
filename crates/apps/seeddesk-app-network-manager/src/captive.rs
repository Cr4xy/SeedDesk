//! Deliberate captive sign-in and recheck, using NetworkManager's current policy.
//! No observation or refresh invokes a network probe or launches a browser.

use super::{dbus_util, model::Reach, nm};
use seeddesk_app_services::dbus::{Error, Message, Value};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub available: Option<bool>,
    pub enabled: Option<bool>,
    pub uri: String,
    pub reach: Reach,
}

impl Status {
    pub fn from_properties(properties: &Value) -> Self {
        Self {
            available: nm::flag(properties, "ConnectivityCheckAvailable"),
            enabled: nm::flag(properties, "ConnectivityCheckEnabled"),
            uri: nm::text(properties, "ConnectivityCheckUri"),
            reach: nm::reach_of(nm::number(properties, "Connectivity")),
        }
    }

    pub fn can_check(&self) -> bool {
        self.available == Some(true) && self.enabled == Some(true)
    }

    pub fn can_sign_in(&self) -> bool {
        self.can_check() && self.reach == Reach::Portal && web_address(&self.uri)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    SignIn,
    Check,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Opened,
    Checked(Reach),
}

/// UI-independent transaction state. Only the matching completion settles it;
/// a background description cannot claim that a browser opened or a check ran.
#[derive(Clone, Debug, Default)]
pub struct Conversation {
    pub pending: Option<(u64, Action)>,
    pub result: Option<Result<Outcome, crate::service_locale::DeferredText>>,
}

impl Conversation {
    pub fn can_begin(&self, action: Action, status: &Status) -> bool {
        self.pending.is_none()
            && match action {
                Action::SignIn => status.can_sign_in(),
                Action::Check => status.can_check(),
            }
    }

    pub fn begin(&mut self, sequence: u64, action: Action, status: &Status) -> bool {
        if !self.can_begin(action, status) {
            return false;
        }
        self.pending = Some((sequence, action));
        self.result = None;
        true
    }

    pub fn finish(
        &mut self,
        sequence: u64,
        result: Result<Outcome, crate::service_locale::DeferredText>,
    ) -> bool {
        if !self.pending.is_some_and(|(pending, _)| pending == sequence) {
            return false;
        }
        self.pending = None;
        self.result = Some(result);
        true
    }
}

fn protocol(reason: &str) -> Error {
    Error::Protocol(reason.into())
}

/// Accept only an ordinary web address supplied by the host's configured
/// checker. Never let provider text select a file, command or URL userinfo.
fn web_address(uri: &str) -> bool {
    if uri.len() > 4096
        || uri.chars().any(|c| c.is_whitespace() || c.is_control())
        || uri.contains('\\')
    {
        return false;
    }
    let Some(rest) = uri
        .strip_prefix("http://")
        .or_else(|| uri.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty() && !authority.contains('@') && !authority.starts_with(':')
}

/// Re-read policy before acting to reject stale UI state; caller must run off the GUI thread using
/// the normal opener.
pub fn perform(
    action: Action,
    mut call: impl FnMut(Message) -> Result<Message, Error>,
    open: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Outcome, Error> {
    let reply = call(dbus_util::get_all_msg(
        nm::SERVICE,
        nm::MANAGER_PATH,
        nm::MANAGER_INTERFACE,
    ))?;
    let [properties] = reply.body.as_slice() else {
        return Err(protocol(
            "NetworkManager did not return its connectivity policy.",
        ));
    };
    let status = Status::from_properties(properties);
    if !status.can_check() {
        return Err(protocol(
            "Connectivity checking is unavailable or switched off. This request did not enable it.",
        ));
    }
    match action {
        Action::SignIn => {
            if status.reach != Reach::Portal {
                return Err(protocol("This network no longer reports that sign-in is needed. Refresh its status before trying again."));
            }
            if !web_address(&status.uri) {
                return Err(protocol(
                    "NetworkManager did not supply a usable web address for sign-in.",
                ));
            }
            open(&status.uri).map_err(Error::Protocol)?;
            Ok(Outcome::Opened)
        }
        Action::Check => {
            let reply = call(Message::call(
                nm::SERVICE,
                nm::MANAGER_PATH,
                nm::MANAGER_INTERFACE,
                "CheckConnectivity",
                Vec::new(),
            ))?;
            let [Value::U32(value @ 0..=4)] = reply.body.as_slice() else {
                return Err(protocol(
                    "NetworkManager returned an unreadable connectivity result.",
                ));
            };
            Ok(Outcome::Checked(nm::reach_of(u64::from(*value))))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn properties(enabled: Option<bool>, reach: u32, uri: &str) -> Value {
        let mut values = vec![
            ("ConnectivityCheckAvailable".into(), Value::Bool(true)),
            ("Connectivity".into(), Value::U32(reach)),
            ("ConnectivityCheckUri".into(), Value::Str(uri.into())),
        ];
        if let Some(enabled) = enabled {
            values.push(("ConnectivityCheckEnabled".into(), Value::Bool(enabled)));
        }
        Value::options(values)
    }
    fn reply(body: Vec<Value>) -> Message {
        Message::call(
            "org.example.Fixture",
            "/fixture",
            "org.example.Fixture",
            "Answer",
            body,
        )
    }
    #[test]
    fn a_conversation_admits_once_and_settles_only_its_own_completion() {
        let status = Status::from_properties(&properties(Some(true), 2, "http://portal.example/"));
        let mut conversation = Conversation::default();
        assert!(conversation.begin(7, Action::SignIn, &status));
        assert!(!conversation.begin(8, Action::Check, &status));
        assert!(!conversation.finish(6, Ok(Outcome::Opened)));
        assert_eq!(conversation.pending, Some((7, Action::SignIn)));
        assert!(conversation.finish(7, Err("The browser could not open.".into())));
        assert!(conversation.result.as_ref().unwrap().is_err());
        assert!(conversation.begin(9, Action::Check, &status));
        assert!(!conversation.finish(7, Ok(Outcome::Opened)));
        assert!(conversation.finish(9, Ok(Outcome::Checked(Reach::Full))));
        assert_eq!(conversation.pending, None);
    }
    #[test]
    fn sign_in_opens_only_the_configured_web_address_without_a_probe() {
        let mut calls = Vec::new();
        let opened = std::cell::RefCell::new(String::new());
        let result = perform(
            Action::SignIn,
            |request| {
                calls.push(request);
                Ok(reply(vec![properties(
                    Some(true),
                    2,
                    "http://portal.example/check",
                )]))
            },
            |uri| {
                *opened.borrow_mut() = uri.into();
                Ok(())
            },
        );
        assert_eq!(result.unwrap(), Outcome::Opened);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].member.as_deref(), Some("GetAll"));
        assert_eq!(*opened.borrow(), "http://portal.example/check");
    }
    #[test]
    fn recheck_is_one_explicit_method_and_preserves_every_result() {
        for (value, reach) in [
            (0, Reach::Unknown),
            (1, Reach::None),
            (2, Reach::Portal),
            (3, Reach::Limited),
            (4, Reach::Full),
        ] {
            let mut methods = Vec::new();
            let result = perform(
                Action::Check,
                |request| {
                    methods.push(request.member.clone().unwrap());
                    assert_eq!(request.path.as_deref(), Some(nm::MANAGER_PATH));
                    Ok(if methods.len() == 1 {
                        reply(vec![properties(Some(true), 2, "http://portal.example/")])
                    } else {
                        assert!(request.body.is_empty());
                        reply(vec![Value::U32(value)])
                    })
                },
                |_| panic!("recheck must not launch a browser"),
            );
            assert_eq!(result.unwrap(), Outcome::Checked(reach));
            assert_eq!(methods, ["GetAll", "CheckConnectivity"]);
        }
    }
    #[test]
    fn disabled_or_missing_policy_never_probes_or_launches() {
        for enabled in [None, Some(false)] {
            for action in [Action::SignIn, Action::Check] {
                let mut calls = 0;
                let result = perform(
                    action,
                    |_| {
                        calls += 1;
                        Ok(reply(vec![properties(
                            enabled,
                            2,
                            "http://portal.example/",
                        )]))
                    },
                    |_| panic!("disabled"),
                );
                assert!(result.is_err());
                assert_eq!(calls, 1);
            }
        }
    }
    #[test]
    fn stale_portal_and_unsafe_addresses_do_not_launch() {
        for (reach, uri) in [
            (4, "http://portal.example/"),
            (2, "file:///etc/passwd"),
            (2, "https://"),
            (2, "https://person:secret@portal.example/"),
            (2, "http://portal.example/\nnext"),
            (2, "http://portal.example/\\path"),
        ] {
            assert!(perform(
                Action::SignIn,
                |_| Ok(reply(vec![properties(Some(true), reach, uri)])),
                |_| panic!("refused URI")
            )
            .is_err());
        }
    }
    #[test]
    fn failures_and_malformed_results_never_become_success_or_retry() {
        let mut calls = 0;
        let result = perform(
            Action::Check,
            |_| {
                calls += 1;
                if calls == 1 {
                    Ok(reply(vec![properties(
                        Some(true),
                        2,
                        "http://portal.example/",
                    )]))
                } else {
                    Err(protocol("denied"))
                }
            },
            |_| panic!(),
        );
        assert!(result.is_err());
        assert_eq!(calls, 2);
        let mut calls = 0;
        assert!(perform(
            Action::Check,
            |_| {
                calls += 1;
                Ok(if calls == 1 {
                    reply(vec![properties(Some(true), 2, "http://portal.example/")])
                } else {
                    reply(vec![Value::U32(9)])
                })
            },
            |_| panic!()
        )
        .is_err());
        assert!(perform(
            Action::SignIn,
            |_| Ok(reply(vec![properties(
                Some(true),
                2,
                "http://portal.example/"
            )])),
            |_| Err("browser unavailable".into())
        )
        .is_err());
    }
}
