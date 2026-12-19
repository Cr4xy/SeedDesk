//! Asynchronous account controller owning all bus, photo, and process work; painting and inspection
//! never open files or hold credentials.

use super::{
    model::{Action, Effect, PictureDraft, PreparedPicture, Reply, Request, State},
    password,
};
use seeddesk_app_media::picture::{self, Limits};
use seeddesk_app_toolkit::user_profile::{
    self, BackgroundTask, Client, Error, Observer, SubmittedIcon,
};
use std::{
    path::Path,
    sync::{mpsc, Arc, Mutex},
};

pub const PICTURE_EDGE: i32 = 256;
/// Decode ordinary camera photos off-thread, including animation's first frame,
/// then retain only a 256px normalized preview and one small PNG in memory.
pub fn prepare_picture(path: &Path) -> Result<PreparedPicture, Error> {
    let picture = picture::read_user_file_for_editing(path, Limits { max_edge: 16384, max_pixels: 64 * 1024 * 1024 })
        .map_err(|_| Error::Invalid("This picture could not be opened. Choose a supported image with at most 64 million pixels.".into()))?
        .fitted_within(PICTURE_EDGE, PICTURE_EDGE).squared();
    let rgba: Vec<u8> = picture
        .pixels()
        .iter()
        .flat_map(|argb| {
            let [a, r, g, b] = argb.to_be_bytes();
            [r, g, b, a]
        })
        .collect();
    let png =
        seeddesk_app_media::png::encode(picture.width() as u32, picture.height() as u32, &rgba)
            .map_err(|_| {
                Error::Invalid("This picture could not be converted. Choose another image.".into())
            })?;
    Ok(PreparedPicture {
        preview: Arc::new(picture),
        png: Arc::new(png),
    })
}

/// Injectable worker boundary; deterministic tests can complete requests with
/// the pure model rather than opening a host service or changing an account.
pub trait Backend: Send {
    fn execute(&mut self, request: &Request) -> Result<Reply, Error>;
}
pub struct HostBackend {
    client: Client,
    cancel: Arc<seeddesk_wait::Flag>,
}
impl HostBackend {
    fn connect(cancel: Arc<seeddesk_wait::Flag>) -> Result<Self, Error> {
        Ok(Self {
            client: Client::system_with_cancel(cancel.clone())?,
            cancel,
        })
    }
}
impl Backend for HostBackend {
    fn execute(&mut self, request: &Request) -> Result<Reply, Error> {
        if self.cancel.is_raised() {
            return Err(Error::Cancelled);
        }
        let profile = match request {
            Request::Refresh => self.client.read()?,
            Request::SetName { name, .. } => self.client.set_real_name(name)?,
            Request::PreparePicture { path, .. } => {
                return prepare_picture(path).map(Reply::Picture)
            }
            Request::SetPicture {
                picture: PictureDraft::Reset,
                ..
            } => self.client.set_icon_file("")?,
            Request::SetPicture {
                picture: PictureDraft::Chosen(picture),
                ..
            } => {
                let submitted = SubmittedIcon::create(&picture.png)?;
                let path = submitted.path().to_str().ok_or_else(|| {
                    Error::Invalid(
                        "Your home folder's path cannot be sent to the account service.".into(),
                    )
                })?;
                let profile = self.client.set_icon_file(path)?;
                submitted.confirm(&profile)?;
                profile
                // submitted guard removes the file on success and every failure.
            }
            Request::SetPicture {
                picture: PictureDraft::Unchanged,
                ..
            } => return Err(Error::Invalid("Choose a picture first.".into())),
        };
        if self.cancel.is_raised() {
            return Err(Error::Cancelled);
        }
        Ok(Reply::Profile(user_profile::snapshot(profile)))
    }
}

pub type Factory =
    Arc<dyn Fn(Arc<seeddesk_wait::Flag>) -> Result<Box<dyn Backend>, Error> + Send + Sync>;
pub struct Controller {
    state: State,
    observer: Option<Observer>,
    factory: Factory,
    work: Option<BackgroundTask>,
    replies: mpsc::Receiver<(u64, Result<Reply, Error>)>,
    send: mpsc::SyncSender<(u64, Result<Reply, Error>)>,
    password: Option<(u64, password::Session)>,
    notify: Arc<dyn Fn() + Send + Sync>,
    #[cfg(test)]
    test_effects: Option<Vec<Effect>>,
}
impl Controller {
    pub fn new() -> Self {
        Self::with_wake(Box::new(|| {}))
    }
    /// Pass the existing Settings Environment::wake() callback here. Worker
    /// completions wake the loop; poll() handles them on the UI thread.
    pub fn with_wake(wake: Box<dyn Fn() + Send>) -> Self {
        let wake = Arc::new(Mutex::new(wake));
        let mut controller = Self::with_backend(
            user_profile::current_uid(),
            Arc::new(|cancel| {
                HostBackend::connect(cancel).map(|host| Box::new(host) as Box<dyn Backend>)
            }),
        );
        controller.notify = Arc::new(move || {
            (wake.lock().unwrap_or_else(|e| e.into_inner()))();
        });
        let notify = controller.notify.clone();
        match Observer::start_with_notify(move || notify()) {
            Ok(observer) => controller.observer = Some(observer),
            Err(error) => controller.state.error = Some(error.to_string()),
        }
        controller
    }
    pub fn with_backend(uid: u32, factory: Factory) -> Self {
        let (send, replies) = mpsc::sync_channel(1);
        Self {
            state: State::new(uid),
            observer: None,
            factory,
            work: None,
            replies,
            send,
            password: None,
            notify: Arc::new(|| {}),
            #[cfg(test)]
            test_effects: None,
        }
    }
    pub fn state(&self) -> &State {
        &self.state
    }
    /// Manual service completions for GUI fixtures; never opens a host bus,
    /// starts a worker or launches passwd. Response without a session uses the
    /// production refusal path, so the page must preserve a retryable prompt.
    #[cfg(test)]
    pub fn with_state(state: State) -> Self {
        let mut controller = Self::with_backend(
            state.uid(),
            Arc::new(|_| panic!("fixture reached host backend")),
        );
        controller.state = state;
        controller.test_effects = Some(Vec::new());
        controller
    }
    #[cfg(test)]
    pub fn test_state(&mut self) -> &mut State {
        &mut self.state
    }
    #[cfg(test)]
    pub fn take_test_effects(&mut self) -> Vec<Effect> {
        std::mem::take(self.test_effects.as_mut().expect("manual controller"))
    }
    pub fn dispatch(&mut self, action: Action) {
        for effect in self.state.act(action) {
            #[cfg(test)]
            if matches!(
                effect,
                Effect::Service { .. } | Effect::PasswordStart { .. }
            ) {
                if let Some(effects) = &mut self.test_effects {
                    effects.push(effect);
                    continue;
                }
            }
            match effect {
                Effect::Service { id, request } => {
                    let (factory, send, notify) =
                        (self.factory.clone(), self.send.clone(), self.notify.clone());
                    match BackgroundTask::spawn("account-settings", move |cancel| {
                        let result = if cancel.is_raised() {
                            Err(Error::Cancelled)
                        } else if let Request::PreparePicture { path, .. } = &request {
                            prepare_picture(path).map(Reply::Picture)
                        } else {
                            factory(cancel.clone())
                                .and_then(|mut backend| backend.execute(&request))
                        };
                        let result = if cancel.is_raised() {
                            Err(Error::Cancelled)
                        } else {
                            result
                        };
                        if send.try_send((id, result)).is_ok() {
                            notify();
                        }
                    }) {
                        Ok(work) => self.work = Some(work),
                        Err(error) => self.state.complete(id, Err(error)),
                    }
                }
                Effect::PasswordStart { dialog } => {
                    let notify = self.notify.clone();
                    match password::Session::start_with_notify(self.state.uid(), move || notify()) {
                        Ok(session) => self.password = Some((dialog, session)),
                        Err(error) => self.state.password_update(
                            dialog,
                            password::View {
                                outcome: Some(password::Outcome::Failed(error)),
                                ..password::View::default()
                            },
                        ),
                    }
                }
                Effect::PasswordRespond {
                    dialog,
                    prompt,
                    secret,
                } => {
                    let result = match self.password.as_ref().filter(|(id, _)| *id == dialog) {
                        Some((_, session)) => session.respond(prompt, secret),
                        None => Err(password::Error::StaleResponse),
                    };
                    self.state
                        .password_response_enqueued(dialog, prompt, result);
                }
                Effect::PasswordCancel => {
                    self.password = None;
                }
            }
        }
    }
    /// Drain already-completed updates from an event-loop callback; never waits.
    /// Returns whether state changed, so the adapter can invalidate its drawing.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut completed = false;
        while let Ok((id, result)) = self.replies.try_recv() {
            self.state.complete(id, result);
            self.work = None;
            changed = true;
            completed = true;
        }
        if let Some(observer) = &self.observer {
            if let Ok(result) = observer.try_recv() {
                // A local readback takes precedence over an observer snapshot
                // which raced that write. Edits remain in the pure model.
                if !completed && self.state.pending.is_none() {
                    self.state.observe(result);
                    changed = true;
                }
            }
            if completed {
                let _ = observer.refresh();
            }
        }
        if let Some((id, session)) = &self.password {
            if let Some(view) = session.try_recv() {
                let finished = view.outcome.is_some();
                self.state.password_update(*id, view);
                if finished {
                    self.password = None;
                }
                changed = true;
            }
        }
        changed
    }
}
impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}
