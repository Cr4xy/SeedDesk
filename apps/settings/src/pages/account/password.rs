//! A native, same-account `passwd` conversation. No shell, root verb, password
//! hash setter, or credential-bearing argv/environment is involved.
//!
//! A PTY is a byte stream, not a PAM message protocol. We expose its live text
//! and a masked response affordance instead of guessing three password stages.
//! Tail text can grow over several reads; it keeps the same response identity.
//! Only the reaped child's successful exit confirms a password change.

use seeddesk_app_toolkit::{account_security, user_profile::BackgroundTask};
use seeddesk_wait::{self as wait, Flag, Receiver, Sender};
use std::{
    fmt,
    sync::{Arc, Mutex},
};

// The supported Linux-PAM conversation can read 511 bytes including newline.
// Refuse longer responses rather than silently changing a truncated password.
const MAX_RESPONSE: usize = 510;
const MAX_OUTPUT: usize = 32 * 1024;
const MAX_RESPONSES: usize = 64;

/// Move the masked editor's string here with `mem::take`. No Clone, Display,
/// serialization, inspection representation or plaintext Debug is provided.
pub struct Secret(Vec<u8>);
impl Secret {
    pub fn new(mut text: String) -> Result<Self, Error> {
        if text.len() > MAX_RESPONSE || text.bytes().any(|b| b.is_ascii_control()) {
            account_security::wipe(&mut text);
            return Err(Error::InvalidResponse);
        }
        Ok(Self(text.into_bytes()))
    }
    fn remembered(&self) -> Self {
        Self(self.0.clone())
    }
}
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([hidden])")
    }
}
impl Drop for Secret {
    fn drop(&mut self) {
        account_security::zero_bytes(&mut self.0);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    InvalidResponse,
    StaleResponse,
    ConversationLost,
    Cancelled,
    Failed,
}
impl Error {
    /// What the page says, as the catalog's key, which is its English wording.
    pub const fn message(&self) -> &'static str {
        match self {
            Self::Unavailable => "The host password program could not be started.",
            Self::InvalidResponse => "The response contains a control character or is too long.",
            Self::StaleResponse => "The password question has changed. Read the current question and try again.",
            Self::ConversationLost => "The password conversation ended without a confirmed result. Check your account before trying again.",
            Self::Cancelled => "The password conversation was cancelled. A password change was not confirmed.",
            Self::Failed => "The host did not change your password. Read its explanation and try again.",
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub id: u64,
    /// The program's own question, or nothing where it asked without one.
    pub text: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Changed,
    Failed(Error),
}
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct View {
    /// Bounded, sanitized host information and policy feedback.
    pub messages: Vec<String>,
    pub prompt: Option<Prompt>,
    pub outcome: Option<Outcome>,
}

pub struct Response {
    pub prompt: u64,
    pub secret: Secret,
}
impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("prompt", &self.prompt)
            .field("secret", &self.secret)
            .finish()
    }
}
/// Fake transports can drive all events without a process, account or clock.
pub enum Event {
    Output(Vec<u8>),
    Response(Response),
    Exit(bool),
    Cancelled,
}
pub trait Transport {
    fn next(&mut self, responses: &Receiver<Response>, cancel: &Flag) -> Result<Event, Error>;
    fn write_response(&mut self, secret: &Secret, cancel: &Flag) -> Result<(), Error>;
    /// Stop and reap the owned process family before returning.
    fn cancel(&mut self);
}

pub struct Conversation {
    line: Vec<u8>,
    remembered: Vec<Secret>,
    view: View,
    next_prompt: u64,
    finished: bool,
}
impl Default for Conversation {
    fn default() -> Self {
        Self {
            line: Vec::with_capacity(MAX_OUTPUT),
            remembered: Vec::new(),
            view: View::default(),
            next_prompt: 1,
            finished: false,
        }
    }
}
impl Conversation {
    #[cfg(test)]
    pub fn view(&self) -> &View {
        &self.view
    }
    fn text(&self, bytes: &[u8]) -> String {
        // Redact full responses and trailing prefix fragments to catch echo split across PTY reads.
        let mut safe = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            let remaining = &bytes[index..];
            let hidden = self
                .remembered
                .iter()
                .filter(|s| !s.0.is_empty())
                .filter_map(|secret| {
                    if remaining.starts_with(&secret.0) {
                        Some(secret.0.len())
                    } else if secret.0.starts_with(remaining) {
                        Some(remaining.len())
                    } else {
                        None
                    }
                })
                .max();
            if let Some(length) = hidden {
                safe.extend_from_slice(b"[hidden]");
                index += length;
            } else {
                safe.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8_lossy(&safe)
            .chars()
            .filter(|c| !c.is_control() || *c == '\t')
            .collect()
    }
    fn remember_line(&mut self) {
        let text = self.text(&self.line);
        if !text.trim().is_empty() {
            self.view.messages.push(text);
            while self.view.messages.len() > 32
                || self.view.messages.iter().map(String::len).sum::<usize>() > MAX_OUTPUT
            {
                self.view.messages.remove(0);
            }
        }
        account_security::zero_bytes(&mut self.line);
        self.line.clear();
    }
    pub fn output(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if self.finished {
            return Ok(());
        }
        for byte in bytes {
            if *byte == b'\n' {
                self.remember_line();
                self.view.prompt = None;
            } else if *byte != b'\r' {
                if self.line.len() >= MAX_OUTPUT {
                    return Err(Error::ConversationLost);
                }
                self.line.push(*byte);
            }
        }
        // PAM prompts lack delimiters and some end with a newline, so fall back to last message;
        // never auto-answer.
        let text = if self.line.is_empty() {
            self.view.messages.last().cloned().unwrap_or_default()
        } else {
            self.text(&self.line)
        };
        match &mut self.view.prompt {
            Some(prompt) => prompt.text = text,
            None => {
                self.view.prompt = Some(Prompt {
                    id: self.next_prompt,
                    text,
                });
                self.next_prompt += 1;
            }
        }
        Ok(())
    }
    pub fn respond<T: Transport>(
        &mut self,
        transport: &mut T,
        response: Response,
        cancel: &Flag,
    ) -> Result<(), Error> {
        if self.finished || self.view.prompt.as_ref().map(|p| p.id) != Some(response.prompt) {
            return Err(Error::StaleResponse);
        }
        if self.remembered.len() >= MAX_RESPONSES {
            return Err(Error::ConversationLost);
        }
        self.remembered.push(response.secret.remembered());
        self.remember_line();
        self.view.prompt = None;
        transport.write_response(&response.secret, cancel)
        // response's allocation is wiped immediately on return; the private
        // redaction copies live only until this one native process ends.
    }
    pub fn finish(&mut self, outcome: Outcome) {
        if self.finished {
            return;
        }
        self.remember_line();
        self.view.prompt = None;
        self.view.outcome = Some(outcome);
        self.remembered.clear(); // Secret::drop wipes each retained copy.
        self.finished = true;
    }
}
impl Drop for Conversation {
    fn drop(&mut self) {
        account_security::zero_bytes(&mut self.line);
    }
}

pub fn run<T: Transport>(
    mut transport: T,
    responses: &Receiver<Response>,
    cancel: &Flag,
    mut publish: impl FnMut(View),
) {
    let mut conversation = Conversation::default();
    loop {
        let event = if cancel.is_raised() {
            Ok(Event::Cancelled)
        } else {
            transport.next(responses, cancel)
        };
        let result = match event {
            Ok(Event::Output(mut bytes)) => {
                let result = conversation.output(&bytes);
                account_security::zero_bytes(&mut bytes);
                result
            }
            Ok(Event::Response(response)) => conversation.respond(&mut transport, response, cancel),
            Ok(Event::Exit(success)) => {
                conversation.finish(if success {
                    Outcome::Changed
                } else {
                    Outcome::Failed(Error::Failed)
                });
                publish(conversation.view.clone());
                break;
            }
            Ok(Event::Cancelled) => Err(Error::Cancelled),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            // An obsolete response is discarded, never fed to a newer prompt.
            if error == Error::StaleResponse {
                continue;
            }
            transport.cancel();
            conversation.finish(Outcome::Failed(error));
            publish(conversation.view.clone());
            break;
        }
        publish(conversation.view.clone());
    }
    // Tests' fake transport proves this cleanup on all paths; production also
    // owns a Drop fallback for panic or failed startup.
    transport.cancel();
}

pub struct Session {
    responses: Sender<Response>,
    view: Arc<Mutex<Option<View>>>,
    worker: BackgroundTask,
}
impl Session {
    /// Starts off-thread. Startup failure arrives as a View outcome.
    pub fn start_with_notify(uid: u32, notify: impl Fn() + Send + 'static) -> Result<Self, Error> {
        let (responses, receive) = wait::sync_channel(1).map_err(|_| Error::Unavailable)?;
        let view = Arc::new(Mutex::new(None));
        let output = view.clone();
        let worker =
            BackgroundTask::spawn("account-password", move |cancel| match Native::start(uid) {
                Ok(native) => run(native, &receive, &cancel, |view| {
                    *output.lock().unwrap_or_else(|e| e.into_inner()) = Some(view);
                    notify();
                }),
                Err(error) => {
                    *output.lock().unwrap_or_else(|e| e.into_inner()) = Some(View {
                        outcome: Some(Outcome::Failed(error)),
                        ..View::default()
                    });
                    notify();
                }
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            responses,
            view,
            worker,
        })
    }
    pub fn respond(&self, prompt: u64, secret: Secret) -> Result<(), Error> {
        self.responses
            .try_send(Response { prompt, secret })
            .map_err(|_| Error::StaleResponse)
    }
    pub fn try_recv(&self) -> Option<View> {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
    pub fn cancel(&self) {
        self.worker.cancel();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Signal cancel without blocking GUI thread; BackgroundTask joins off-thread while worker
        // reaps passwd.
        self.cancel();
    }
}

struct Native(seeddesk_app_toolkit::user_profile::PasswordProcess);
impl Native {
    fn start(uid: u32) -> Result<Self, Error> {
        seeddesk_app_toolkit::user_profile::PasswordProcess::start(uid)
            .map(Self)
            .map_err(process_error)
    }
}
fn process_error(error: seeddesk_app_toolkit::user_profile::PasswordIoError) -> Error {
    use seeddesk_app_toolkit::user_profile::PasswordIoError;
    match error {
        PasswordIoError::Unavailable => Error::Unavailable,
        PasswordIoError::Lost => Error::ConversationLost,
        PasswordIoError::Cancelled => Error::Cancelled,
    }
}
impl Transport for Native {
    fn next(&mut self, responses: &Receiver<Response>, cancel: &Flag) -> Result<Event, Error> {
        use seeddesk_app_toolkit::user_profile::PasswordEvent;
        loop {
            match self.0.next(responses, cancel).map_err(process_error)? {
                PasswordEvent::Output(mut bytes) => {
                    return Ok(Event::Output(std::mem::take(&mut bytes.0)))
                }
                PasswordEvent::Exit(success) => return Ok(Event::Exit(success)),
                PasswordEvent::Cancelled => return Ok(Event::Cancelled),
                PasswordEvent::ResponseReady => match responses.try_recv() {
                    Ok(response) => return Ok(Event::Response(response)),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        return Ok(Event::Cancelled)
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => continue,
                },
            }
        }
    }
    fn write_response(&mut self, secret: &Secret, cancel: &Flag) -> Result<(), Error> {
        self.0
            .write_response(&secret.0, cancel)
            .map_err(process_error)
    }
    fn cancel(&mut self) {
        self.0.cancel();
    }
}
