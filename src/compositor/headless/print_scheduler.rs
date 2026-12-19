//! A Rust IPP peer at the production socket, inside a test's private /run.
//! Only CUPS is replaced: the portal snapshots descriptors, encodes requests,
//! reads capabilities and submits jobs through its ordinary printing client.

use super::*;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::sync::{atomic::AtomicBool, Mutex};

const SOCKET: &str = "/run/cups/cups.sock";
const MAX_REQUEST: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Job {
    pub(super) attributes: BTreeMap<String, Vec<u8>>,
    pub(super) document: Vec<u8>,
}

#[derive(Default)]
struct State {
    jobs: Vec<Job>,
    refused: bool,
    lose_reply: bool,
}

pub(super) struct Scheduler {
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Scheduler {
    pub(super) fn start() -> Self {
        seeddesk_test_seal::assert_sealed("the printing scheduler");
        fs::create_dir_all("/run/cups").expect("the seal's own CUPS directory");
        let listener = UnixListener::bind(SOCKET).expect("bind the sealed production CUPS socket");
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, stopping) = (state.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.expect("accept a print request");
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                serve(stream, &shared);
            }
        });
        Self {
            state,
            stop,
            thread: Some(thread),
        }
    }

    pub(super) fn jobs(&self) -> Vec<Job> {
        self.state.lock().unwrap().jobs.clone()
    }

    pub(super) fn refuse(&self, refused: bool) {
        self.state.lock().unwrap().refused = refused;
    }

    pub(super) fn lose_reply(&self) {
        self.state.lock().unwrap().lose_reply = true;
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = UnixStream::connect(SOCKET);
        let outcome = self.thread.take().unwrap().join();
        let _ = fs::remove_file(SOCKET);
        if !std::thread::panicking() {
            outcome.expect("the print scheduler failed");
        }
    }
}

fn attribute(body: &mut Vec<u8>, tag: u8, name: &str, value: &[u8]) {
    body.push(tag);
    body.extend(u16::try_from(name.len()).unwrap().to_be_bytes());
    body.extend(name.as_bytes());
    body.extend(u16::try_from(value.len()).unwrap().to_be_bytes());
    body.extend(value);
}

fn text(body: &mut Vec<u8>, tag: u8, name: &str, value: &str) {
    attribute(body, tag, name, value.as_bytes());
}

fn number(body: &mut Vec<u8>, tag: u8, name: &str, value: u32) {
    attribute(body, tag, name, &value.to_be_bytes());
}

fn integer_field(attributes: &BTreeMap<String, Vec<u8>>, name: &str) -> Option<u32> {
    let bytes: [u8; 4] = attributes.get(name)?.as_slice().try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn job_state(job: &Job) -> u32 {
    integer_field(&job.attributes, "job-state").unwrap_or(3)
}

fn job_record(body: &mut Vec<u8>, index: usize, job: &Job) {
    body.push(2);
    number(body, 0x21, "job-id", index as u32 + 1);
    text(
        body,
        0x45,
        "job-printer-uri",
        "ipp://localhost/printers/Fixture",
    );
    for name in ["job-name", "job-originating-user-name"] {
        if let Some(value) = job.attributes.get(name) {
            attribute(body, 0x42, name, value);
        }
    }
    number(body, 0x23, "job-state", job_state(job));
    text(body, 0x44, "job-state-reasons", "none");
}

fn printer(body: &mut Vec<u8>, refused: bool) {
    body.push(4);
    for (name, value) in [
        ("printer-name", "Fixture"),
        ("printer-state-reasons", "none"),
        ("media-supported", "iso_a4_210x297mm"),
        ("media-default", "iso_a4_210x297mm"),
        ("sides-default", "one-sided"),
        ("print-color-mode-default", "monochrome"),
        ("document-format-supported", "application/pdf"),
    ] {
        text(body, 0x44, name, value);
    }
    for (name, values) in [
        (
            "sides-supported",
            &["one-sided", "two-sided-long-edge", "two-sided-short-edge"][..],
        ),
        ("print-color-mode-supported", &["monochrome", "color"][..]),
    ] {
        for (i, value) in values.iter().enumerate() {
            text(body, 0x44, if i == 0 { name } else { "" }, value);
        }
    }
    number(body, 0x23, "printer-state", 3);
    attribute(
        body,
        0x22,
        "printer-is-accepting-jobs",
        &[u8::from(!refused)],
    );
    let range = [1_u32.to_be_bytes(), 9_u32.to_be_bytes()].concat();
    attribute(body, 0x33, "copies-supported", &range);
    number(body, 0x21, "copies-default", 1);
}

fn fields(body: &[u8]) -> (BTreeMap<String, Vec<u8>>, &[u8]) {
    let mut fields = BTreeMap::new();
    let mut cursor = 8;
    let mut name = String::new();
    while cursor < body.len() {
        let tag = body[cursor];
        cursor += 1;
        if tag == 3 {
            return (fields, &body[cursor..]);
        }
        if tag < 0x10 {
            continue;
        }
        let mut field = || {
            let length = usize::from(u16::from_be_bytes(
                body[cursor..cursor + 2].try_into().unwrap(),
            ));
            cursor += 2;
            let value = &body[cursor..cursor + length];
            cursor += length;
            value
        };
        let next = field();
        if !next.is_empty() {
            name = String::from_utf8(next.to_vec()).unwrap();
        }
        fields.insert(name.clone(), field().to_vec());
    }
    panic!("an IPP request ended before its attributes");
}

fn serve(mut stream: UnixStream, shared: &Mutex<State>) {
    // Socket timeouts bound only a stalled test peer. No assertion uses them.
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    stream.set_write_timeout(Some(HANG_GUARD)).unwrap();
    let mut input = BufReader::new(&stream);
    let mut first = String::new();
    input.read_line(&mut first).unwrap();
    assert!(first.starts_with("POST "), "{first}");
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').expect("an HTTP header");
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let length: usize = headers["content-length"].parse().unwrap();
    assert!(length <= MAX_REQUEST, "oversized print request");
    let mut request = vec![0; length];
    input.read_exact(&mut request).unwrap();
    drop(input);
    let (attributes, document) = fields(&request);
    let user = String::from_utf8(attributes["requesting-user-name"].clone()).unwrap();
    assert_eq!(headers["authorization"], format!("PeerCred {user}"));
    let operation = u16::from_be_bytes(request[2..4].try_into().unwrap());
    let mut state = shared.lock().unwrap();
    let target = integer_field(&attributes, "job-id")
        .and_then(|id| id.checked_sub(1))
        .and_then(|index| usize::try_from(index).ok())
        .filter(|index| *index < state.jobs.len());
    let status: u16 = if matches!(operation, 8 | 9 | 0xc | 0xd) && target.is_none() {
        0x406
    } else if operation == 2 && state.refused {
        0x500
    } else {
        0
    };
    let mut reply = vec![2, 0];
    reply.extend(status.to_be_bytes());
    reply.extend(&request[4..8]);
    reply.push(1);
    text(&mut reply, 0x47, "attributes-charset", "utf-8");
    text(&mut reply, 0x48, "attributes-natural-language", "en");
    match operation {
        0x4002 | 0x4001 | 0xb => printer(&mut reply, state.refused),
        0xa => {
            let which = attributes
                .get("which-jobs")
                .map(Vec::as_slice)
                .unwrap_or(b"not-completed");
            let first = integer_field(&attributes, "first-index")
                .unwrap_or(1)
                .saturating_sub(1) as usize;
            let limit = integer_field(&attributes, "limit").unwrap_or(u32::MAX) as usize;
            let own = attributes.get("my-jobs").is_some_and(|value| value == &[1]);
            for (index, job) in state
                .jobs
                .iter()
                .enumerate()
                .filter(|(_, job)| match which {
                    b"not-completed" => job_state(job) < 7,
                    b"completed" => job_state(job) >= 7,
                    _ => true,
                })
                // CUPS applies first-index before the requesting-user filter.
                .skip(first)
                .filter(|(_, job)| {
                    !own || job
                        .attributes
                        .get("job-originating-user-name")
                        .is_some_and(|owner| owner == user.as_bytes())
                })
                .take(limit)
            {
                job_record(&mut reply, index, job);
            }
        }
        9 if status == 0 => {
            let index = target.unwrap();
            job_record(&mut reply, index, &state.jobs[index]);
        }
        8 | 0xc | 0xd if status == 0 => {
            let job = &mut state.jobs[target.unwrap()];
            if job
                .attributes
                .get("job-originating-user-name")
                .is_some_and(|owner| owner == user.as_bytes())
            {
                job.attributes.insert(
                    "job-state".into(),
                    match operation {
                        8 => 7_u32,
                        0xc => 4,
                        _ => 3,
                    }
                    .to_be_bytes()
                    .to_vec(),
                );
            } else {
                reply[2..4].copy_from_slice(&0x403_u16.to_be_bytes());
            }
        }
        8 | 9 | 0xc | 0xd => {}
        2 if status == 0 => {
            let mut attributes = attributes;
            attributes.insert("job-originating-user-name".into(), user.as_bytes().to_vec());
            state.jobs.push(Job {
                attributes,
                document: document.to_vec(),
            });
            reply.push(2);
            number(&mut reply, 0x21, "job-id", state.jobs.len() as u32);
            if state.lose_reply {
                return;
            }
        }
        2 => {}
        other => panic!("unexpected IPP operation {other:#x}"),
    }
    reply.push(3);
    drop(state);
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len()).unwrap();
    stream.write_all(&reply).unwrap();
}
