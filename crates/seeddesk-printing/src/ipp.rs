use crate::{
    state_text, valid_keyword, valid_name, Device, Error, Job, Options, Printer, Snapshot,
    StatePresentation, MAX_JOBS, MAX_PRINTERS, MAX_VALUES,
};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    time::{Duration, Instant},
};

const LIMIT: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);
/// Search duration (6s, slower than other requests) so backends talking to sleeping network
/// printers still catch late replies.
pub const DEVICE_SEARCH: Duration = Duration::from_secs(6);
/// The streamed answer to a search arrives while it is still going on, so it
/// has to be allowed to take longer than the search itself.
const DEVICE_TIMEOUT: Duration = Duration::from_secs(9);
static SERIAL: AtomicU32 = AtomicU32::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attribute {
    Text(Vec<String>),
    Integer(Vec<u32>),
    Boolean(bool),
    Range(u32, u32),
}
pub type Group = BTreeMap<String, Attribute>;
pub struct IppResponse {
    pub status: u16,
    pub groups: Vec<(u8, Group)>,
    pub(crate) scheduler: Option<crate::SchedulerIdentity>,
}

enum Body<'a> {
    Slice(&'a [u8]),
    Snapshot(&'a crate::DocumentSnapshot),
}
impl Body<'_> {
    fn len(&self) -> u64 {
        match self {
            Self::Slice(bytes) => bytes.len() as u64,
            Self::Snapshot(document) => document.len(),
        }
    }
    fn read_at(&self, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
        match self {
            Self::Snapshot(document) => document.read_at(out, offset),
            Self::Slice(bytes) => {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let count = out.len().min(bytes.len() - start);
                out[..count].copy_from_slice(&bytes[start..start + count]);
                Ok(count)
            }
        }
    }
}

fn content_length(header: usize, document: u64) -> Result<u64, Error> {
    document.checked_add(header as u64).ok_or(Error::Invalid)
}

fn transfer_body(
    length: u64,
    mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
    mut write: impl FnMut(&[u8]) -> std::io::Result<usize>,
    cancelled: &AtomicBool,
) -> std::io::Result<()> {
    let mut buffer = [0; 64 * 1024];
    let mut offset = 0u64;
    while offset < length {
        if cancelled.load(Ordering::Acquire) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let room = (length - offset).min(buffer.len() as u64) as usize;
        let count = read(&mut buffer[..room], offset)?;
        if count == 0 || count > room {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        let mut at = 0;
        while at < count {
            if cancelled.load(Ordering::Acquire) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let written = write(&buffer[at..count])?;
            if written == 0 || written > count - at {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            at += written;
        }
        offset += count as u64;
    }
    Ok(())
}

fn strings(group: &Group, name: &str) -> Vec<String> {
    match group.get(name) {
        Some(Attribute::Text(v)) => v.clone(),
        _ => Vec::new(),
    }
}
fn first(group: &Group, name: &str) -> String {
    strings(group, name).into_iter().next().unwrap_or_default()
}
fn number(group: &Group, name: &str) -> Option<u32> {
    match group.get(name) {
        Some(Attribute::Integer(v)) => v.first().copied(),
        _ => None,
    }
}
fn boolean(group: &Group, name: &str) -> bool {
    matches!(group.get(name), Some(Attribute::Boolean(true)))
}

#[derive(Clone)]
pub struct Client {
    socket: PathBuf,
    user: String,
    preferences: bool,
}
impl Client {
    pub fn local() -> Self {
        // CUPS_SERVER's Unix-socket form is also useful to run an isolated scheduler.
        // Remote servers are not silently substituted for the local service.
        let socket = std::env::var_os("CUPS_SERVER")
            .filter(|v| Path::new(v).is_absolute())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/run/cups/cups.sock"));
        Self {
            socket,
            user: std::env::var("USER").unwrap_or_else(|_| "unknown".into()),
            preferences: true,
        }
    }
    /// Use the broker-authenticated account in a process whose environment is
    /// deliberately empty. Socket selection stays identical to `local`.
    pub fn local_for_user(user: &str) -> Self {
        Self {
            user: user.to_owned(),
            ..Self::local()
        }
    }

    pub fn at(socket: PathBuf, user: String) -> Self {
        Self {
            socket,
            user,
            preferences: false,
        }
    }
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn snapshot(&self) -> Result<Snapshot, Error> {
        let response = match self.request(0x4002, "/", vec![], vec![], &[], false) {
            Err(Error::Gone) => IppResponse {
                status: 0,
                groups: vec![],
                scheduler: None,
            },
            result => result?,
        };
        let mut printers = Vec::new();
        for (_, group) in response
            .groups
            .iter()
            .filter(|(tag, _)| *tag == 4)
            .take(MAX_PRINTERS)
        {
            let name = first(group, "printer-name");
            if !valid_name(&name) {
                continue;
            }
            // Get-Printers does not consistently include capabilities. Query each
            // selected queue separately, outside the UI thread.
            printers.push(Printer {
                name,
                identity: crate::administration::queue_identity(&response, group),
                state: state_text(
                    number(group, "printer-state").unwrap_or(0),
                    &strings(group, "printer-state-reasons"),
                    false,
                ),
                state_presentation: Some(StatePresentation::from_ipp(
                    number(group, "printer-state").unwrap_or(0),
                    &strings(group, "printer-state-reasons"),
                    false,
                )),
                accepting: boolean(group, "printer-is-accepting-jobs"),
                media: vec![],
                sides: vec![],
                color: vec![],
                formats: vec![],
                max_copies: 1,
                defaults: Options {
                    copies: 1,
                    ..Options::default()
                },
            });
        }
        printers.sort_by(|a, b| a.name.cmp(&b.name));
        let jobs = self.jobs()?;
        let system_default = self
            .request(0x4001, "/", vec![], vec![], &[], false)
            .ok()
            .and_then(|r| {
                r.groups.into_iter().find_map(|(_, g)| {
                    let n = first(&g, "printer-name");
                    valid_name(&n).then_some(n)
                })
            });
        let default = self
            .preferences
            .then(crate::process::user_default)
            .flatten()
            .or(system_default)
            .filter(|name| printers.iter().any(|p| &p.name == name));
        Ok(Snapshot {
            printers,
            jobs,
            default,
        })
    }

    pub fn printer(&self, name: &str) -> Result<Printer, Error> {
        if !valid_name(name) {
            return Err(Error::Invalid);
        }
        let response = self.request(
            0xb,
            "/",
            vec![text(0x45, "printer-uri", &uri(name))],
            vec![],
            &[],
            false,
        )?;
        let group = response
            .groups
            .iter()
            .find(|(tag, _)| *tag == 4)
            .map(|(_, group)| group)
            .ok_or(Error::Gone)?;
        let keywords = |key: &str| {
            strings(group, key)
                .into_iter()
                .filter(|s| valid_keyword(s))
                .take(MAX_VALUES)
                .collect::<Vec<_>>()
        };
        let media = keywords("media-supported");
        let sides = keywords("sides-supported");
        let color = keywords("print-color-mode-supported");
        let default = |key: &str, supported: &[String]| {
            let v = first(group, key);
            supported
                .iter()
                .find(|s| **s == v)
                .or_else(|| supported.first())
                .cloned()
                .unwrap_or_default()
        };
        let max_copies = match group.get("copies-supported") {
            Some(Attribute::Range(_, high)) => (*high).clamp(1, 99),
            _ => 1,
        };
        let mut defaults = Options {
            media: default("media-default", &media),
            sides: default("sides-default", &sides),
            color: default("print-color-mode-default", &color),
            copies: number(group, "copies-default")
                .unwrap_or(1)
                .clamp(1, max_copies),
        };
        if self.preferences {
            crate::process::apply_user_preferences(
                name,
                &mut defaults,
                &media,
                &sides,
                &color,
                max_copies,
            );
        }
        let printer = Printer {
            name: name.into(),
            identity: crate::administration::queue_identity(&response, group),
            state: state_text(
                number(group, "printer-state").unwrap_or(0),
                &strings(group, "printer-state-reasons"),
                false,
            ),
            state_presentation: Some(StatePresentation::from_ipp(
                number(group, "printer-state").unwrap_or(0),
                &strings(group, "printer-state-reasons"),
                false,
            )),
            accepting: boolean(group, "printer-is-accepting-jobs"),
            media,
            sides,
            color,
            formats: keywords("document-format-supported"),
            max_copies,
            defaults,
        };
        if printer.valid() {
            Ok(printer)
        } else {
            Err(Error::Unsupported)
        }
    }

    /// Query the service's discovery backends and keep only actual IPP endpoints for driverless
    /// queues; DNS-SD service names are resolved by the concurrent advertisement search.
    pub fn devices(&self) -> Result<Vec<Device>, Error> {
        let response = self.request(
            0x400b,
            "/",
            vec![
                integer("timeout", DEVICE_SEARCH.as_secs() as u32),
                integer("limit", MAX_PRINTERS as u32),
            ],
            vec![],
            &[],
            false,
        )?;
        Ok(response
            .groups
            .iter()
            .filter(|(tag, _)| *tag == 4)
            .take(MAX_PRINTERS)
            .filter_map(|(_, group)| {
                // A file, serial or parallel device is not something a
                // driverless queue can be added for.
                if !matches!(first(group, "device-class").as_str(), "network" | "direct") {
                    return None;
                }
                let address = crate::driverless_address(&first(group, "device-uri"))?;
                let model = first(group, "device-make-and-model");
                let model = if model.is_empty() || model == "Unknown" {
                    first(group, "device-info")
                } else {
                    model
                };
                Some(Device {
                    model: crate::device_label(&model),
                    address,
                })
            })
            .collect())
    }

    /// Current work is queried independently of the deliberately bounded history.
    /// CUPS's first-index cursor keeps each response bounded, without allowing
    /// an old history prefix to hide a current job.
    pub fn jobs(&self) -> Result<Vec<Job>, Error> {
        let mut jobs = self.current_jobs()?;
        for job in self.job_page("completed", 1, true)?.0 {
            // A job may finish between the two queries. Keep its newer state.
            if let Some(old) = jobs.iter_mut().find(|old| old.id == job.id) {
                *old = job;
            } else {
                jobs.push(job);
            }
        }
        Ok(jobs)
    }

    /// No completed history is queried by a resident current-work observer.
    pub fn current_jobs(&self) -> Result<Vec<Job>, Error> {
        let mut jobs: Vec<Job> = Vec::new();
        let mut positions = BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut first_index: u32 = 1;
        loop {
            let (page, identities) = self.job_page("not-completed", first_index, false)?;
            let full = identities.len() == MAX_JOBS;
            let previous_count = seen.len();
            seen.extend(identities);
            for job in page {
                if let Some(index) = positions.get(&job.id) {
                    jobs[*index] = job;
                } else {
                    positions.insert(job.id, jobs.len());
                    jobs.push(job);
                }
            }
            if !full {
                break;
            }
            if seen.len() == previous_count {
                // A peer that ignores the cursor cannot supply a complete view.
                return Err(Error::Invalid);
            }
            first_index = first_index
                .checked_add(MAX_JOBS as u32)
                .filter(|n| *n <= i32::MAX as u32)
                .ok_or(Error::Invalid)?;
        }
        Ok(jobs)
    }

    fn job_page(
        &self,
        which: &str,
        first_index: u32,
        own: bool,
    ) -> Result<(Vec<Job>, Vec<u32>), Error> {
        let response = self.request(
            0xa,
            "/",
            vec![
                text(0x45, "printer-uri", "ipp://localhost/"),
                text(0x44, "which-jobs", which),
                (0x22, "my-jobs".into(), vec![u8::from(own)]),
                integer("first-index", first_index),
                integer("limit", MAX_JOBS as u32),
            ],
            vec![],
            &[],
            false,
        )?;
        let mut jobs = Vec::new();
        let mut identities = Vec::new();
        for (_, group) in response.groups.iter().filter(|(tag, _)| *tag == 2) {
            if identities.len() == MAX_JOBS {
                return Err(Error::Invalid);
            }
            let id = number(group, "job-id")
                .filter(|id| *id > 0 && *id <= i32::MAX as u32)
                .ok_or(Error::Invalid)?;
            identities.push(id);
            // CUPS applies first-index before my-jobs filtering. Traverse the
            // raw current list, keeping no other account's names or documents.
            if first(group, "job-originating-user-name") == self.user {
                jobs.push(self.read_job(group)?);
            }
        }
        Ok((jobs, identities))
    }

    fn read_job(&self, group: &Group) -> Result<Job, Error> {
        let id = number(group, "job-id").ok_or(Error::Invalid)?;
        let destination = first(group, "job-printer-uri")
            .rsplit('/')
            .next()
            .ok_or(Error::Invalid)?
            .to_owned();
        if id == 0 || id > i32::MAX as u32 || !valid_name(&destination) {
            return Err(Error::Invalid);
        }
        // Exact lookup does not support my-jobs: request and validate the owner.
        if first(group, "job-originating-user-name") != self.user {
            // A positive foreign-owner record is outside this account's job
            // inventory. Unlike an authorization failure with no job facts,
            // it must retire an exact own-job observer rather than poll forever.
            return Err(Error::Gone);
        }
        let state = number(group, "job-state").unwrap_or(0);
        let reasons = strings(group, "job-state-reasons");
        Ok(Job {
            id,
            destination,
            name: {
                let name = first(group, "job-name");
                if name.is_empty() {
                    name
                } else {
                    crate::job_name(&name)
                }
            },
            state: state_text(state, &reasons, true),
            state_presentation: Some(StatePresentation::from_ipp(state, &reasons, true)),
            completed_sheets: number(group, "job-media-sheets-completed"),
            total_sheets: number(group, "job-media-sheets"),
            active: (3..=6).contains(&state),
        })
    }

    /// Reconfirm one exact own job, including its destination, independently of
    /// any visible inventory, history bound or list position.
    pub fn job(&self, destination: &str, id: u32) -> Result<Job, Error> {
        if !valid_name(destination) || id == 0 || id > i32::MAX as u32 {
            return Err(Error::Invalid);
        }
        let response = self.request(
            9,
            &format!("/jobs/{id}"),
            vec![
                text(0x45, "printer-uri", &uri(destination)),
                integer("job-id", id),
            ],
            vec![],
            &[],
            false,
        )?;
        let mut groups = response.groups.iter().filter(|(tag, _)| *tag == 2);
        let (_, group) = groups.next().ok_or(Error::Gone)?;
        if groups.next().is_some() {
            return Err(Error::Invalid);
        }
        let job = self.read_job(group)?;
        if job.id != id || job.destination != destination {
            return Err(Error::Gone);
        }
        Ok(job)
    }

    pub fn cancel(&self, destination: &str, id: u32) -> Result<(), Error> {
        if !self.job(destination, id)?.active {
            return Err(Error::Gone);
        }
        match self.mutate_job(8, destination, id) {
            Ok(()) => Ok(()),
            // Only a positive exact cancelled record resolves a lost reply.
            // Absence from a bounded list, completion or failure cannot do so.
            Err(Error::Uncertain) => match self.job(destination, id) {
                Ok(job)
                    if job
                        .state_presentation
                        .is_some_and(|s| s.base == crate::StateBase::Cancelled) =>
                {
                    Ok(())
                }
                _ => Err(Error::Uncertain),
            },
            Err(error) => Err(error),
        }
    }

    pub fn hold(&self, destination: &str, id: u32) -> Result<Job, Error> {
        self.set_held(destination, id, true)
    }
    pub fn release(&self, destination: &str, id: u32) -> Result<Job, Error> {
        self.set_held(destination, id, false)
    }
    fn set_held(&self, destination: &str, id: u32, held: bool) -> Result<Job, Error> {
        let before = self.job(destination, id)?;
        if !(if held {
            before.can_hold()
        } else {
            before.can_release()
        }) {
            return Err(if before.active {
                Error::Refused
            } else {
                Error::Gone
            });
        }
        let result = self.mutate_job(if held { 0xc } else { 0xd }, destination, id);
        if let Err(error) = &result {
            if *error != Error::Uncertain {
                return Err(error.clone());
            }
        }
        let current = self.job(destination, id).map_err(|_| Error::Uncertain)?;
        if result.is_err()
            && !(if held {
                current.can_release()
            } else {
                current.can_hold()
            })
        {
            return Err(Error::Uncertain);
        }
        // Never fabricate Held/Queued. The job can finish while the reply arrives.
        Ok(current)
    }
    fn mutate_job(&self, operation: u16, destination: &str, id: u32) -> Result<(), Error> {
        self.request(
            operation,
            &format!("/jobs/{id}"),
            vec![
                text(0x45, "printer-uri", &uri(destination)),
                integer("job-id", id),
            ],
            vec![],
            &[],
            true,
        )
        .map(|_| ())
    }

    pub fn submit(
        &self,
        printer: &Printer,
        options: &Options,
        document: &[u8],
        cancelled: &AtomicBool,
    ) -> Result<u32, Error> {
        self.submit_named(
            printer,
            options,
            "Application document",
            document,
            cancelled,
        )
    }

    pub fn submit_named(
        &self,
        printer: &Printer,
        options: &Options,
        title: &str,
        document: &[u8],
        cancelled: &AtomicBool,
    ) -> Result<u32, Error> {
        self.submit_body(
            printer,
            options,
            &crate::job_name(title),
            Body::Slice(document),
            cancelled,
        )
    }

    pub fn submit_snapshot(
        &self,
        printer: &Printer,
        options: &Options,
        document: &crate::DocumentSnapshot,
        cancelled: &AtomicBool,
    ) -> Result<u32, Error> {
        self.submit_body(
            printer,
            options,
            document.title(),
            Body::Snapshot(document),
            cancelled,
        )
    }

    fn submit_body(
        &self,
        printer: &Printer,
        options: &Options,
        title: &str,
        document: Body<'_>,
        cancelled: &AtomicBool,
    ) -> Result<u32, Error> {
        let mut header = [0; 5];
        if !printer.supports(options)
            || document
                .read_at(&mut header, 0)
                .map_err(|_| Error::DocumentRead)?
                != header.len()
            || &header != b"%PDF-"
        {
            return Err(Error::Invalid);
        }
        let current = self.printer(&printer.name)?;
        if !current.supports(options) || !current.formats.iter().any(|f| f == "application/pdf") {
            return Err(Error::Unsupported);
        }
        if !current.accepting {
            return Err(Error::Refused);
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let mut job = vec![integer("copies", options.copies)];
        if let Body::Snapshot(snapshot) = &document {
            if let Some(collate) = snapshot.collate {
                job.push(text(
                    0x44,
                    "multiple-document-handling",
                    if collate {
                        "separate-documents-collated-copies"
                    } else {
                        "separate-documents-uncollated-copies"
                    },
                ));
            }
        }
        for (key, value) in [
            ("media", &options.media),
            ("sides", &options.sides),
            ("print-color-mode", &options.color),
        ] {
            if !value.is_empty() {
                job.push(text(0x44, key, value));
            }
        }
        // One HTTP connection and one Print-Job. No retry of partial writes,
        // redirects, authorization challenges, timeouts or lost responses.
        let response = self.request_body(
            2,
            &format!("/printers/{}", printer.name),
            vec![
                text(0x45, "printer-uri", &uri(&printer.name)),
                text(0x49, "document-format", "application/pdf"),
                text(0x42, "job-name", title),
                (0x22, "ipp-attribute-fidelity".into(), vec![1]),
            ],
            job,
            document,
            true,
            cancelled,
        )?;
        response
            .groups
            .iter()
            .find_map(|(_, g)| number(g, "job-id"))
            .filter(|id| *id > 0 && *id <= i32::MAX as u32)
            .ok_or(Error::Uncertain)
    }

    pub(crate) fn request(
        &self,
        operation: u16,
        path: &str,
        attrs: Vec<Wire>,
        job: Vec<Wire>,
        document: &[u8],
        mutation: bool,
    ) -> Result<IppResponse, Error> {
        self.request_body(
            operation,
            path,
            attrs,
            job,
            Body::Slice(document),
            mutation,
            &AtomicBool::new(false),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn request_body(
        &self,
        operation: u16,
        path: &str,
        attrs: Vec<Wire>,
        job: Vec<Wire>,
        document: Body<'_>,
        mutation: bool,
        cancelled: &AtomicBool,
    ) -> Result<IppResponse, Error> {
        // Searching for devices is the one request that waits for hardware and
        // the network rather than for the scheduler's own records.
        let limit = if operation == 0x400b {
            DEVICE_TIMEOUT
        } else {
            TIMEOUT
        };
        // CUPS checks this name against SO_PEERCRED on the connected Unix
        // socket. It is never a password, and must not introduce HTTP syntax.
        if self.user.is_empty()
            || self.user.len() > 255
            || !self.user.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Error::Invalid);
        }
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed).max(1);
        let mut body = vec![2, 0];
        body.extend(operation.to_be_bytes());
        body.extend(serial.to_be_bytes());
        body.push(1);
        for a in [
            text(0x47, "attributes-charset", "utf-8"),
            text(0x48, "attributes-natural-language", "en"),
        ]
        .into_iter()
        .chain(attrs)
        .chain([text(0x42, "requesting-user-name", &self.user)])
        {
            encode_attribute(&mut body, a)?;
        }
        // Request only the bounded scalar capabilities we consume. In particular,
        // huge media-col databases and vendor collections are not needed here.
        let requested: &[&str] = match operation {
            0x4001 | 0x4002 => &[
                "printer-name",
                "printer-state",
                "printer-state-reasons",
                "printer-is-accepting-jobs",
                "printer-id",
            ],
            0xb => &[
                "printer-name",
                "printer-id",
                "printer-state",
                "printer-state-reasons",
                "printer-is-accepting-jobs",
                "media-supported",
                "media-default",
                "sides-supported",
                "sides-default",
                "print-color-mode-supported",
                "print-color-mode-default",
                "document-format-supported",
                "copies-supported",
                "copies-default",
            ],
            0x400b => &[
                "device-class",
                "device-info",
                "device-make-and-model",
                "device-uri",
            ],
            9 | 0xa => &[
                "job-name",
                "job-originating-user-name",
                "job-id",
                "job-printer-uri",
                "job-state",
                "job-state-reasons",
                "job-media-sheets",
                "job-media-sheets-completed",
            ],
            _ => &[],
        };
        for (i, value) in requested.iter().enumerate() {
            encode_attribute(
                &mut body,
                text(
                    0x44,
                    if i == 0 { "requested-attributes" } else { "" },
                    value,
                ),
            )?;
        }
        if !job.is_empty() {
            body.push(2);
            for a in job {
                encode_attribute(&mut body, a)?;
            }
        }
        body.push(3);
        let started = Instant::now();
        // Enable response credentials before the scheduler can write anything.
        let mut stream = crate::administration::ResponseStream::new(connect(&self.socket)?)?;
        // Send local peer authentication with the first request. A mutation
        // must never be replayed in response to an authentication challenge.
        let header = format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: PeerCred {}\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", self.user, content_length(body.len(), document.len())?);
        let uncertain = |_| {
            if mutation {
                Error::Uncertain
            } else {
                Error::Unavailable
            }
        };
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        for bytes in [header.as_bytes(), body.as_slice()] {
            for chunk in bytes.chunks(64 * 1024) {
                stream
                    .set_write_timeout(Some(remaining(started, limit).map_err(|_| uncertain(()))?))
                    .map_err(|_| uncertain(()))?;
                stream.write_all(chunk).map_err(|_| uncertain(()))?;
            }
        }
        transfer_body(
            document.len(),
            |bytes, offset| document.read_at(bytes, offset),
            |bytes| {
                // Renew the existing no-progress allowance after every successful write.
                stream.set_write_timeout(Some(limit))?;
                stream.write(bytes)
            },
            cancelled,
        )
        .map_err(|_| uncertain(()))?;
        let response_started = if document.len() == 0 {
            started
        } else {
            Instant::now()
        };
        let response =
            read_http(&mut stream, response_started, limit).map_err(|error| match error {
                Error::Unauthorized | Error::Unsupported | Error::Gone | Error::Refused => error,
                _ if mutation => Error::Uncertain,
                _ => Error::Unavailable,
            })?;
        let mut response = decode(&response, serial).map_err(|_| {
            if mutation {
                Error::Uncertain
            } else {
                Error::Unavailable
            }
        })?;
        if matches!(operation, 0xb | 0x4002) {
            response.scheduler = stream.scheduler(&self.socket).ok();
        }
        match response.status {
            0..=0xff => Ok(response),
            // An empty inventory is no failure, and its reply still names the scheduler.
            0x406 if operation == 0x4002 => Ok(response),
            0x401..=0x403 => Err(Error::Unauthorized),
            0x406 | 0x407 => Err(Error::Gone),
            0x40a | 0x40b | 0x410 => Err(Error::Unsupported),
            _ => Err(Error::Refused),
        }
    }
}

fn uri(name: &str) -> String {
    format!("ipp://localhost/printers/{name}")
}
type Wire = (u8, String, Vec<u8>);
fn text(tag: u8, name: &str, value: &str) -> Wire {
    (tag, name.into(), value.as_bytes().to_vec())
}
fn integer(name: &str, value: u32) -> Wire {
    (0x21, name.into(), value.to_be_bytes().to_vec())
}
fn encode_attribute(body: &mut Vec<u8>, (tag, name, value): Wire) -> Result<(), Error> {
    if name.len() > 255 || value.len() > 1024 {
        return Err(Error::Invalid);
    }
    body.push(tag);
    body.extend((name.len() as u16).to_be_bytes());
    body.extend(name.as_bytes());
    body.extend((value.len() as u16).to_be_bytes());
    body.extend(value);
    Ok(())
}
fn remaining(started: Instant, limit: Duration) -> Result<Duration, Error> {
    limit
        .checked_sub(started.elapsed())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Unavailable)
}

fn connect(path: &Path) -> Result<UnixStream, Error> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zero is a valid initial sockaddr_un; all accessed fields are set below.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(Error::Invalid);
    }
    address.sun_family = libc::AF_UNIX as _;
    for (dest, value) in address.sun_path.iter_mut().zip(bytes) {
        *dest = *value as _;
    }
    // SAFETY: socket has no pointer arguments; OwnedFd takes only successful results.
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw < 0 {
        return Err(Error::Unavailable);
    }
    // SAFETY: raw is newly allocated and uniquely owned.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: address points to a fully initialized sockaddr_un of the supplied size.
    let result = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            std::mem::size_of_val(&address) as _,
        )
    };
    if result != 0 {
        return Err(Error::Unavailable);
    }
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn read_http(
    stream: &mut crate::administration::ResponseStream,
    started: Instant,
    limit: Duration,
) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    let header_end = loop {
        if data.len() >= 16 * 1024 {
            return Err(Error::Unavailable);
        }
        stream.set_read_timeout(Some(remaining(started, limit)?))?;
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        data.push(byte[0]);
        if data.ends_with(b"\r\n\r\n") {
            break data.len();
        }
    };
    let header = std::str::from_utf8(&data[..header_end]).map_err(|_| Error::Unavailable)?;
    let mut status = header.lines().next().unwrap_or_default().split_whitespace();
    if !matches!(status.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(Error::Unavailable);
    }
    match status.next() {
        Some("200") => {}
        Some("401" | "403") => return Err(Error::Unauthorized),
        Some("404") => return Err(Error::Gone),
        Some("413" | "415") => return Err(Error::Unsupported),
        Some("400") => return Err(Error::Refused),
        _ => return Err(Error::Unavailable),
    }
    let length = header
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok());
    let chunked = header
        .lines()
        .any(|l| l.eq_ignore_ascii_case("Transfer-Encoding: chunked"));
    if length.is_some() && chunked {
        return Err(Error::Unavailable);
    }
    let mut output = Vec::new();
    if let Some(length) = length.filter(|len| *len <= LIMIT) {
        output.resize(length, 0);
        for chunk in output.chunks_mut(64 * 1024) {
            stream.set_read_timeout(Some(remaining(started, limit)?))?;
            stream.read_exact(chunk)?;
        }
    } else if chunked {
        loop {
            let mut line = Vec::new();
            while !line.ends_with(b"\r\n") {
                if line.len() > 64 {
                    return Err(Error::Unavailable);
                }
                stream.set_read_timeout(Some(remaining(started, limit)?))?;
                let mut b = [0];
                stream.read_exact(&mut b)?;
                line.push(b[0]);
            }
            let size = std::str::from_utf8(&line)
                .ok()
                .and_then(|s| usize::from_str_radix(s.trim(), 16).ok())
                .ok_or(Error::Unavailable)?;
            if size == 0 {
                break;
            }
            if size > LIMIT.saturating_sub(output.len()) {
                return Err(Error::Unavailable);
            }
            let start = output.len();
            output.resize(start + size, 0);
            for chunk in output[start..].chunks_mut(64 * 1024) {
                stream.set_read_timeout(Some(remaining(started, limit)?))?;
                stream.read_exact(chunk)?;
            }
            let mut crlf = [0; 2];
            stream.read_exact(&mut crlf)?;
            if crlf != *b"\r\n" {
                return Err(Error::Unavailable);
            }
        }
    } else {
        return Err(Error::Unavailable);
    }
    Ok(output)
}

pub fn decode(bytes: &[u8], serial: u32) -> Result<IppResponse, Error> {
    if bytes.len() < 9
        || bytes.len() > LIMIT
        || bytes[4..8] != serial.to_be_bytes()
        || !(1..=2).contains(&bytes[0])
    {
        return Err(Error::Invalid);
    }
    let mut response = IppResponse {
        status: u16::from_be_bytes([bytes[2], bytes[3]]),
        groups: vec![],
        scheduler: None,
    };
    let mut cursor = 8;
    let mut last = String::new();
    let mut count = 0;
    while cursor < bytes.len() {
        let tag = bytes[cursor];
        cursor += 1;
        if tag == 3 {
            return Ok(response);
        }
        if tag < 0x10 {
            if response.groups.len() > MAX_JOBS + MAX_PRINTERS + 8 {
                return Err(Error::Invalid);
            }
            response.groups.push((tag, BTreeMap::new()));
            last.clear();
            continue;
        }
        count += 1;
        if count > 16384 {
            return Err(Error::Invalid);
        }
        let mut field = || -> Result<&[u8], Error> {
            let n = bytes.get(cursor..cursor + 2).ok_or(Error::Invalid)?;
            let length = u16::from_be_bytes([n[0], n[1]]) as usize;
            cursor += 2;
            let v = bytes.get(cursor..cursor + length).ok_or(Error::Invalid)?;
            cursor += length;
            Ok(v)
        };
        let name = field()?;
        if !name.is_empty() {
            last = std::str::from_utf8(name)
                .map_err(|_| Error::Invalid)?
                .into();
        }
        let value = field()?;
        if last.is_empty() || last.len() > 255 {
            return Err(Error::Invalid);
        }
        let group = &mut response.groups.last_mut().ok_or(Error::Invalid)?.1;
        match tag {
            0x21 | 0x23 if value.len() == 4 => {
                let n = u32::from_be_bytes(value.try_into().unwrap());
                match group
                    .entry(last.clone())
                    .or_insert_with(|| Attribute::Integer(vec![]))
                {
                    Attribute::Integer(v) => {
                        if v.len() < MAX_VALUES {
                            v.push(n);
                        }
                    }
                    _ => return Err(Error::Invalid),
                }
            }
            0x22 if value.len() == 1 => {
                group.insert(last.clone(), Attribute::Boolean(value[0] != 0));
            }
            0x33 if value.len() == 8 => {
                group.insert(
                    last.clone(),
                    Attribute::Range(
                        u32::from_be_bytes(value[..4].try_into().unwrap()),
                        u32::from_be_bytes(value[4..].try_into().unwrap()),
                    ),
                );
            }
            0x41 | 0x42 | 0x44..=0x49 => {
                let text = std::str::from_utf8(value).map_err(|_| Error::Invalid)?;
                if text.len() > 4096 {
                    return Err(Error::Invalid);
                }
                match group
                    .entry(last.clone())
                    .or_insert_with(|| Attribute::Text(vec![]))
                {
                    Attribute::Text(v) => {
                        if v.len() < MAX_VALUES {
                            v.push(text.into());
                        }
                    }
                    _ => return Err(Error::Invalid),
                }
            }
            _ => {}
        }
    }
    Err(Error::Invalid)
}

#[cfg(test)]
mod streaming_tests {
    use super::*;
    #[test]
    fn streamed_body_uses_bounded_chunks_and_exact_lengths_above_the_old_limit() {
        let length = 64 * 1024 * 1024 + 23;
        assert_eq!(content_length(317, length), Ok(length + 317));
        assert_eq!(content_length(1, u64::MAX), Err(Error::Invalid));
        let mut read_total = 0u64;
        let mut written = 0u64;
        transfer_body(
            length,
            |buffer, offset| {
                assert!(buffer.len() <= 64 * 1024);
                assert_eq!(offset, read_total);
                let count = buffer.len().min(17003);
                buffer[..count].fill(0x42);
                read_total += count as u64;
                Ok(count)
            },
            |buffer| {
                assert!(buffer.iter().all(|&b| b == 0x42));
                let count = buffer.len().min(701);
                written += count as u64;
                Ok(count)
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(read_total, length);
        assert_eq!(written, length);
    }
    #[test]
    fn cancelled_short_and_failed_streams_stop_without_replay() {
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let error = transfer_body(
            10,
            |buffer, _| {
                buffer.fill(7);
                Ok(buffer.len())
            },
            |buffer| {
                calls += 1;
                cancel.store(true, Ordering::Release);
                Ok(buffer.len().min(1))
            },
            &cancel,
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
        assert_eq!(calls, 1);
        let error = transfer_body(
            10,
            |_, _| Ok(0),
            |_| panic!("a short input is never sent"),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        let error = transfer_body(
            10,
            |_, _| Err(std::io::ErrorKind::PermissionDenied.into()),
            |_| panic!("a failed read is never sent"),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        let error = transfer_body(
            10,
            |buffer, _| Ok(buffer.len()),
            |_| Err(std::io::ErrorKind::StorageFull.into()),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
    }
}
