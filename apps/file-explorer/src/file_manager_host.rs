//! Ordinary-window service and metadata workers. The properties panel
//! ([`crate::properties_view`]) reads the Host and closes its exact lifetime.
use super::*;
use seeddesk_app_file_browser::{file_manager, file_properties};

pub(super) enum Event {
    Intent(file_manager::Event),
    Acknowledged(u64, Result<(), String>),
    PropertiesReady,
}

pub(super) struct Connection {
    pub host: file_manager::Host,
    properties: Option<file_properties::Worker>,
    acknowledgments: Option<file_manager::Acknowledgments>,
    listener: Option<file_manager::Listener>,
}

impl Connection {
    pub fn start(desk: &mut Desk<Explorer>) -> Result<Self, Box<dyn std::error::Error>> {
        let mut connection = Self {
            host: file_manager::Host::default(),
            properties: None,
            acknowledgments: None,
            listener: None,
        };
        // Tests inject completions and intents directly, with no session
        // subscription or metadata race participating in their assertions.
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
        let ready = events.clone();
        connection.properties = Some(file_properties::Worker::spawn(move || {
            let _ = ready.send(Event::PropertiesReady);
        })?);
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
        if let Some(worker) = &self.properties {
            if let Some(lifetime) = update.cancel_properties {
                worker.cancel(lifetime);
            }
            if let Some(request) = &update.properties {
                worker.submit(request.clone());
            }
        }
        if let (Some(id), Some(worker)) = (update.acknowledge, &self.acknowledgments) {
            if let Err(reason) = worker.submit(id) {
                eprintln!("file-explorer: {reason}");
            }
        }
    }

    fn poll(&mut self) -> bool {
        self.properties
            .as_ref()
            .and_then(file_properties::Worker::poll)
            .is_some_and(|completion| self.host.properties_completed(completion))
    }

    /// Call after the panel is shown, on this exact window surface.
    pub fn properties_shown(&mut self, desk: &mut Desk<Explorer>, window: WindowId, lifetime: u64) {
        if let Some(token) = self.host.properties_shown(lifetime) {
            desk.activate_with_token(window, &token);
        }
    }

    /// Close is GUI-neutral: the panel calls this with the lifetime it
    /// displayed. A late close never dismisses the next properties request.
    pub fn close_properties(&mut self, lifetime: u64) -> bool {
        if !self.host.close_properties(lifetime) {
            return false;
        }
        if let Some(worker) = &self.properties {
            worker.cancel(lifetime);
        }
        true
    }

    pub fn close(&mut self) {
        if let (Some(lifetime), Some(worker)) = (self.host.close(), &self.properties) {
            worker.cancel(lifetime);
        }
        self.listener.take();
        self.acknowledgments.take();
        self.properties.take();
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
            Event::Acknowledged(_, Ok(())) | Event::PropertiesReady => {
                file_manager::Update::default()
            }
        };
        connection.apply(&update);
        self.dirty |= update.changed | connection.poll();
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
        self.dirty |= update.changed | connection.poll();
        if let Some(token) = update.activation_token {
            desk.activate_with_token(self.window, &token);
        }
    }
}
