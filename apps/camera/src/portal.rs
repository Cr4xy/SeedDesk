//! Requests camera access via org.freedesktop.portal.Camera (AccessCamera Response signal, then
//! OpenPipeWireRemote fd).
//! The grant belongs to this bus connection, so keeping it open holds the camera and closing it
//! tells the desktop it is no longer wanted.

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use seeddesk_app_services::dbus::{self, Connection, Message, NoCalls, Value};
use seeddesk_pipewire::camera::{Camera, Frame, Status};

use crate::view::State;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const CAMERA: &str = "org.freedesktop.portal.Camera";
const REQUEST: &str = "org.freedesktop.portal.Request";
/// How long the portal may take to answer a call. The person's own answer
/// to the consent question arrives later, as a signal, and has no limit.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How often the worker looks up from the bus to see whether the window
/// has closed.
const LOOK_UP: Duration = Duration::from_millis(250);

pub trait Pictures: Send {
    fn take(&self) -> (Status, Option<Frame>);
    fn recycle(&self, frame: Frame);
}

impl Pictures for Camera {
    fn take(&self) -> (Status, Option<Frame>) {
        Camera::take(self)
    }

    fn recycle(&self, frame: Frame) {
        Camera::recycle(self, frame);
    }
}

pub enum Event {
    Opened(Box<dyn Pictures>),
    Ended(State),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allowed,
    Refused,
    NoCamera,
    NewLogin,
    Unavailable,
}

impl Answer {
    fn state(self) -> State {
        match self {
            Self::Allowed => State::Starting,
            Self::Refused => State::Refused,
            Self::NoCamera => State::NoCamera,
            Self::NewLogin => State::NewLogin,
            Self::Unavailable => State::Unavailable,
        }
    }
}

/// What one `Response` to `AccessCamera` says: 0 is allowed; 1 was declined
/// or cancelled, which the person did or let happen; 2 names why the portal
/// could not ask.
pub fn response_answer(code: u32, results: &Value) -> Answer {
    let error = results.entry("error").and_then(Value::as_str);
    match (code, error) {
        (0, _) => Answer::Allowed,
        (1, _) => Answer::Refused,
        (_, Some("no_camera")) => Answer::NoCamera,
        (_, Some("new_login_needed")) => Answer::NewLogin,
        _ => Answer::Unavailable,
    }
}

/// The portal's words for a refusal that logging out and back in once clears.
const NEW_LOGIN_DETAIL: &str = "The camera can be used after logging out and logging back in once.";

pub fn open_answer(error: &dbus::Error) -> Answer {
    match error {
        dbus::Error::Remote { name, text } => match name.as_str() {
            "org.freedesktop.portal.Error.NotAllowed" => Answer::Refused,
            _ if text == "No camera is connected." => Answer::NoCamera,
            _ if text == NEW_LOGIN_DETAIL => Answer::NewLogin,
            _ => Answer::Unavailable,
        },
        _ => Answer::Unavailable,
    }
}

pub fn request_path(sender: &str, token: &str) -> String {
    let sender = sender
        .trim_start_matches(':')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>();
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

/// Starts the worker. It sends one [`Event`], calling `wake` after it, and
/// then holds the camera's grant until `stop` is set.
pub fn start(
    wake: impl Fn() + Send + Sync + Clone + 'static,
) -> (mpsc::Receiver<Event>, Arc<AtomicBool>) {
    let (events, received) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("camera portal".to_owned())
        .spawn({
            let events = events.clone();
            let wake = wake.clone();
            move || {
                let mut bus = None;
                let event = match ask(&stopping, &mut bus) {
                    Ok(remote) => {
                        let waking = wake.clone();
                        match Camera::open(remote, waking) {
                            Ok(camera) => Event::Opened(Box::new(camera)),
                            Err(error) => {
                                eprintln!("camera: {error}");
                                Event::Ended(State::Unavailable)
                            }
                        }
                    }
                    Err(answer) => Event::Ended(answer.state()),
                };
                if events.send(event).is_err() {
                    return;
                }
                wake();
                // The grant lasts as long as this connection does.
                if let Some(mut bus) = bus {
                    while !stopping.load(Ordering::Acquire) {
                        if bus.wait_for_message(LOOK_UP).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    if spawned.is_err() {
        let _ = events.send(Event::Ended(State::Unavailable));
        wake();
    }
    (received, stop)
}

/// Asks for the camera and opens its remote, leaving the connection the
/// grant belongs to in `kept`.
fn ask(stop: &AtomicBool, kept: &mut Option<Connection>) -> Result<OwnedFd, Answer> {
    let unavailable = |error: dbus::Error| {
        eprintln!("camera: {error}");
        Answer::Unavailable
    };
    let mut bus = Connection::session_receiving_descriptors().map_err(unavailable)?;
    let token = format!("seeddesk_camera_{}", std::process::id());
    let expected = request_path(bus.unique_name(), &token);
    // The answer is addressed to this connection; the rule is for buses that
    // deliver addressed signals only to those who asked for them.
    let _ = bus.call_with_timeout(
        Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            vec![Value::Str(format!(
                "type='signal',interface='{REQUEST}',member='Response',path='{expected}'"
            ))],
        ),
        &mut NoCalls,
        CALL_TIMEOUT,
    );
    let request = bus
        .call_with_timeout(
            Message::call(
                PORTAL,
                PORTAL_PATH,
                CAMERA,
                "AccessCamera",
                vec![Value::options([(
                    "handle_token".to_owned(),
                    Value::Str(token),
                )])],
            ),
            &mut NoCalls,
            CALL_TIMEOUT,
        )
        .map_err(|error| match open_answer(&error) {
            Answer::Unavailable => unavailable(error),
            answer => answer,
        })?;
    let handle = request
        .body
        .first()
        .and_then(Value::as_str)
        .unwrap_or(&expected)
        .to_owned();
    let answer = loop {
        if stop.load(Ordering::Acquire) {
            return Err(Answer::Unavailable);
        }
        let Some(message) = bus.wait_for_message(LOOK_UP).map_err(unavailable)? else {
            continue;
        };
        if message.kind == dbus::MESSAGE_TYPE_SIGNAL
            && message.path.as_deref() == Some(handle.as_str())
            && message.addressed() == (REQUEST, "Response")
        {
            let code = message.body.first().and_then(Value::as_u64).unwrap_or(2);
            let empty = Value::empty_options();
            let results = message.body.get(1).unwrap_or(&empty);
            break response_answer(u32::try_from(code).unwrap_or(2), results);
        }
    };
    if answer != Answer::Allowed {
        return Err(answer);
    }
    let (reply, mut descriptors) = bus
        .call_receiving_descriptors(
            Message::call(
                PORTAL,
                PORTAL_PATH,
                CAMERA,
                "OpenPipeWireRemote",
                vec![Value::empty_options()],
            ),
            &mut NoCalls,
            CALL_TIMEOUT,
        )
        .map_err(|error| match open_answer(&error) {
            Answer::Unavailable => unavailable(error),
            answer => answer,
        })?;
    let index = reply
        .body
        .first()
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .filter(|index| *index < descriptors.len())
        .ok_or(Answer::Unavailable)?;
    *kept = Some(bus);
    Ok(descriptors.swap_remove(index))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn results(error: Option<&str>) -> Value {
        Value::options(error.map(|error| ("error".to_owned(), Value::Str(error.to_owned()))))
    }

    #[test]
    fn a_response_says_whether_the_person_allowed_the_camera() {
        assert_eq!(response_answer(0, &results(None)), Answer::Allowed);
        assert_eq!(
            response_answer(1, &results(Some("denied"))),
            Answer::Refused
        );
        assert_eq!(response_answer(1, &results(None)), Answer::Refused);
        assert_eq!(
            response_answer(2, &results(Some("no_camera"))),
            Answer::NoCamera
        );
        assert_eq!(
            response_answer(2, &results(Some("backend_unavailable"))),
            Answer::Unavailable
        );
        assert_eq!(response_answer(2, &results(None)), Answer::Unavailable);
        assert_eq!(
            response_answer(2, &results(Some("new_login_needed"))),
            Answer::NewLogin
        );
        assert_eq!(Answer::NewLogin.state(), State::NewLogin);
    }

    #[test]
    fn a_refused_remote_is_put_the_way_the_portal_meant_it() {
        let remote = |name: &str, text: &str| dbus::Error::Remote {
            name: name.to_owned(),
            text: text.to_owned(),
        };
        assert_eq!(
            open_answer(&remote(
                "org.freedesktop.portal.Error.NotAllowed",
                "Camera access was denied."
            )),
            Answer::Refused
        );
        assert_eq!(
            open_answer(&remote(
                "org.freedesktop.portal.Error.Failed",
                "No camera is connected."
            )),
            Answer::NoCamera
        );
        assert_eq!(
            open_answer(&remote(
                "org.freedesktop.portal.Error.Failed",
                "The camera service is unavailable."
            )),
            Answer::Unavailable
        );
        assert_eq!(
            open_answer(&remote(
                "org.freedesktop.portal.Error.Failed",
                "The camera can be used after logging out and logging back in once."
            )),
            Answer::NewLogin
        );
        assert_eq!(
            open_answer(&dbus::Error::Transport("gone".to_owned())),
            Answer::Unavailable
        );
    }

    #[test]
    fn the_request_handle_is_named_after_the_sender_and_token() {
        assert_eq!(
            request_path(":1.42", "seeddesk_camera_7"),
            "/org/freedesktop/portal/desktop/request/1_42/seeddesk_camera_7"
        );
    }
}
