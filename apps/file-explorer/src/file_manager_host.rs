//! Ordinary-window service for other programs' requests to show folders, files and their
//! properties. The shared browser shows all of them, in its own dialog where that is one.
use super::*;
use seeddesk_app_file_browser::file_manager;

pub(super) enum Event {
    Intent(file_manager::Event),
    Acknowledged(u64, Result<(), String>),
}

pub(super) struct Connection {
    pub host: file_manager::Host,
    /// The properties request the last frame drew the dialog of.
    painted: Option<u64>,
    /// The one the host has been told is shown.
    reported: Option<u64>,
    acknowledgments: Option<file_manager::Acknowledgments>,
    listener: Option<file_manager::Listener>,
}

impl Connection {
    pub fn start(desk: &mut Desk<Explorer>) -> Result<Self, Box<dyn std::error::Error>> {
        let mut connection = Self {
            host: file_manager::Host::default(),
            painted: None,
            reported: None,
            acknowledgments: None,
            listener: None,
        };
        // Tests inject intents directly, with no session subscription
        // participating in their assertions.
        if cfg!(test) {
            return Ok(connection);
        }
        let (events, incoming) = channel::channel();
        desk.handle()
            .insert_source(incoming, |event, _, shell: &mut Shell<Explorer>| {
                if let channel::Event::Msg(event) = event {
                    shell.app.file_manager_event(&mut shell.desk, event);
                }
            })
            .map_err(|error| format!("cannot listen for file-manager requests: {error}"))?;
        let answered = events.clone();
        connection.acknowledgments =
            Some(file_manager::Acknowledgments::spawn(move |id, answer| {
                let _ = answered.send(Event::Acknowledged(id, answer));
            })?);
        let request = std::env::var(portal_chooser::DESKTOP_REQUEST_ENV).unwrap_or_default();
        let ticket = file_manager::ticket_in(&request).map(str::to_owned);
        connection.listener = Some(file_manager::Listener::start(ticket, move |event| {
            events.send(Event::Intent(event)).is_ok()
        })?);
        Ok(connection)
    }

    fn apply(&self, update: &file_manager::Update) {
        if let (Some(id), Some(worker)) = (update.acknowledge, &self.acknowledgments) {
            if let Err(reason) = worker.submit(id) {
                eprintln!("file-explorer: {reason}");
            }
        }
    }

    /// A frame was drawn with the dialog answering `lifetime`, or with none.
    pub fn painted(&mut self, lifetime: Option<u64>) {
        self.painted = lifetime;
        if lifetime.is_none() {
            self.reported = None;
        }
    }

    /// Whether the loop has to turn again to report a dialog just drawn.
    pub fn report_waits(&self) -> bool {
        self.painted.is_some()
            && self.painted != self.reported
            && self.painted == self.host.properties_request()
    }

    /// After the frame that drew a request's dialog, tell the host it is shown, once. The host
    /// hands back the focus the asking program passed on, for this exact window.
    pub fn report_shown(&mut self, desk: &mut Desk<Explorer>, window: WindowId) {
        if !self.report_waits() {
            return;
        }
        self.reported = self.painted;
        let shown = self
            .painted
            .and_then(|lifetime| self.host.properties_shown(lifetime));
        if let Some(token) = shown {
            desk.activate_with_token(window, &token);
        }
    }

    pub fn close(&mut self) {
        self.host.close();
        self.listener.take();
        self.acknowledgments.take();
    }
}

impl Explorer {
    pub(super) fn file_manager_event(&mut self, desk: &mut Desk<Self>, event: Event) {
        let (Some(connection), Browser::Own(app)) = (&mut self.file_manager, &mut self.app) else {
            return;
        };
        let update = match event {
            Event::Intent(event) => connection.host.event(app, event),
            Event::Acknowledged(id, Err(reason)) => {
                eprintln!("file-explorer: file-manager acknowledgment {id}: {reason}");
                return;
            }
            Event::Acknowledged(_, Ok(())) => file_manager::Update::default(),
        };
        connection.apply(&update);
        self.dirty |= update.changed;
        if let Some(token) = update.activation_token {
            desk.activate_with_token(self.window, &token);
        }
        self.flush_requests(desk);
        self.noted(desk, FrameTrigger::Service);
        if self.dirty {
            desk.redraw(self.window);
        }
    }

    pub(super) fn settle_file_manager(&mut self, desk: &mut Desk<Self>) {
        let (Some(connection), Browser::Own(app)) = (&mut self.file_manager, &mut self.app) else {
            return;
        };
        let update = connection.host.settle(app);
        connection.apply(&update);
        self.dirty |= update.changed;
        if let Some(token) = update.activation_token {
            desk.activate_with_token(self.window, &token);
        }
    }
}
