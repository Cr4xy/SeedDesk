//! Giving a task more or less of the processor.
//!
//! Anyone may make their own program *less* favoured, but making one *more*
//! favoured than an ordinary program takes a privilege this window does not
//! have and should not have. SeedDesk's broker has it, and lends it through
//! one small request: give one of your own processes a niceness from -10 to 19.
//! Which niceness "high" means is decided here, not there.
//!
//! The request names the process by its number and the moment it started, so
//! a number handed out again to a new process after the chosen one ended is
//! refused rather than obeyed. The broker refuses another account's process,
//! and SeedDesk's own background work, whose place behind the desktop is not
//! something to undo one process at a time.
//!
//! The same endpoint gives a process whole cores of its own: its own and
//! everything it started run on them, and nothing else does, until it ends or
//! its cores are given back. How many is asked for here; which cores is the
//! broker's choice, and the broker says how many could still be given.
//!
//! The bytes of the requests and their answers mirror SeedDesk's
//! `src/process_priority.rs` and `src/dedicated_cores.rs` exactly. The window
//! keeps its own copy so that it stays an independent package, as it does for
//! **Point at...**.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const REQUEST_MAGIC: [u8; 4] = *b"SDP1";
/// A transport bound; its exchanges run on the window's worker.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Ahead of every ordinary program when the processor is busy: roughly
    /// nine times an ordinary program's share, and the most SeedDesk allows.
    High,
    Normal,
    /// Behind every ordinary program when the processor is busy: about a
    /// tenth of an ordinary program's share.
    Low,
}

impl Priority {
    pub const fn nice(self) -> i32 {
        match self {
            Self::High => -10,
            Self::Normal => 0,
            Self::Low => 10,
        }
    }

    /// The priority a niceness is, and nothing for one no choice here gives: a
    /// process someone set to 5 or 19 has none of these priorities.
    pub const fn of(nice: i32) -> Option<Self> {
        match nice {
            -10 => Some(Self::High),
            0 => Some(Self::Normal),
            10 => Some(Self::Low),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::High => crate::locale::text("High priority"),
            Self::Normal => crate::locale::text("Normal priority"),
            Self::Low => crate::locale::text("Low priority"),
        }
    }

    #[cfg(test)]
    pub fn words(self) -> &'static str {
        match self {
            Self::High => crate::locale::text("high priority"),
            Self::Normal => crate::locale::text("normal priority"),
            Self::Low => crate::locale::text("low priority"),
        }
    }
}

/// The broker's one-byte answers, as numbered on the wire.
const APPLIED: u8 = 1;
const GONE: u8 = 2;
const NOT_YOURS: u8 = 3;
const BACKGROUND_WORK: u8 = 4;
const MALFORMED: u8 = 5;
const FAILED: u8 = 6;

pub fn set(pid: i32, start_ticks: u64, priority: Priority) -> Result<(), crate::locale::Error> {
    let mut stream = connect()?;
    exchange(&mut stream, pid, start_ticks, priority)
}

/// Shared app interface: fixed layout declaration and exact broker credentials.
fn connect() -> Result<UnixStream, crate::locale::Error> {
    seeddesk_app_services::broker_socket::connect(
        seeddesk_app_services::broker_socket::BrokerSocket::ProcessPriority,
    )
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => {
            crate::locale::error("Restart SeedDesk to change priorities.", &[])
        }
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::InvalidInput => {
            crate::locale::error(
                "This window cannot reach SeedDesk to change priorities: {error}",
                &[("error", &(error).to_string())],
            )
        }
        _ => crate::locale::error(UNANSWERED, &[]),
    })
}

const UNANSWERED: &str = "SeedDesk did not answer.";

fn encode_request(magic: [u8; 4], pid: u32, start_ticks: u64, payload: [u8; 4]) -> [u8; 20] {
    let mut bytes = [0; 20];
    bytes[..4].copy_from_slice(&magic);
    bytes[4..8].copy_from_slice(&pid.to_le_bytes());
    bytes[8..16].copy_from_slice(&start_ticks.to_le_bytes());
    bytes[16..].copy_from_slice(&payload);
    bytes
}

fn send_request(
    stream: &mut UnixStream,
    pid: i32,
    make: impl FnOnce(u32) -> [u8; 20],
) -> Result<(), crate::locale::Error> {
    let Ok(pid) = u32::try_from(pid) else {
        return Err(crate::locale::error(
            "{pid} does not name one process.",
            &[("pid", &pid.to_string())],
        ));
    };
    let unanswered = |_| crate::locale::error(UNANSWERED, &[]);
    stream
        .set_read_timeout(Some(ANSWER_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(ANSWER_TIMEOUT)))
        .and_then(|()| stream.write_all(&make(pid)))
        .map_err(unanswered)
}

fn exchange(
    stream: &mut UnixStream,
    pid: i32,
    start_ticks: u64,
    priority: Priority,
) -> Result<(), crate::locale::Error> {
    send_request(stream, pid, |pid| {
        request(pid, start_ticks, priority.nice())
    })?;
    let mut answer = [0];
    stream
        .read_exact(&mut answer)
        .map_err(|_| crate::locale::error(UNANSWERED, &[]))?;
    match answer[0] {
        APPLIED => Ok(()),
        refused => Err(crate::locale::error(reason(refused), &[])),
    }
}

/// The request as the broker reads it: the magic, then the process number,
/// its start ticks and the niceness, each little-endian.
fn request(pid: u32, start_ticks: u64, nice: i32) -> [u8; 20] {
    encode_request(REQUEST_MAGIC, pid, start_ticks, nice.to_le_bytes())
}

fn reason(answer: u8) -> &'static str {
    match answer {
        GONE => "It has already ended.",
        NOT_YOURS => {
            "It runs as another account, and SeedDesk changes the priority of your own \
             programs only."
        }
        BACKGROUND_WORK => {
            "It is part of SeedDesk's background work, which always runs behind the desktop."
        }
        MALFORMED => "SeedDesk did not understand the request.",
        FAILED => "The machine refused.",
        _ => "SeedDesk answered something this window does not understand.",
    }
}

const CORES_REQUEST_MAGIC: [u8; 4] = *b"SDC1";
const ASK_ONLY: u32 = u32::MAX;
const GIVE_BACK: u32 = 0;
const NOT_THAT_MANY: u8 = 7;
const UNAVAILABLE: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cores {
    /// The whole cores it has of its own now; zero for none.
    pub held: u8,
    /// The most it could have, counting those it has.
    pub most: u8,
}

pub fn ask(pid: i32, start_ticks: u64) -> Result<Cores, crate::locale::Error> {
    cores(pid, start_ticks, ASK_ONLY)
}

/// Dedicates `count` whole cores (minimum 1) to the process and everything it started, or updates
/// its allocation; errors if fewer cores are free.
pub fn dedicate(pid: i32, start_ticks: u64, count: u8) -> Result<Cores, crate::locale::Error> {
    cores(pid, start_ticks, u32::from(count.max(1)))
}

pub fn give_back(pid: i32, start_ticks: u64) -> Result<Cores, crate::locale::Error> {
    cores(pid, start_ticks, GIVE_BACK)
}

fn cores(pid: i32, start_ticks: u64, count: u32) -> Result<Cores, crate::locale::Error> {
    let mut stream = connect()?;
    exchange_cores(&mut stream, pid, start_ticks, count)
}

fn exchange_cores(
    stream: &mut UnixStream,
    pid: i32,
    start_ticks: u64,
    count: u32,
) -> Result<Cores, crate::locale::Error> {
    let (offered, unavailable) = exchange_cores_available(stream, pid, start_ticks, count)?;
    offered.ok_or_else(|| crate::locale::error(unavailable.unwrap_or(UNANSWERED), &[]))
}

/// A positive unavailable reply is distinct from an unanswered transaction.
pub fn ask_available(pid: i32, start_ticks: u64) -> Result<Option<Cores>, crate::locale::Error> {
    exchange_cores_available(&mut connect()?, pid, start_ticks, ASK_ONLY)
        .map(|(offered, _)| offered)
}

fn exchange_cores_available(
    stream: &mut UnixStream,
    pid: i32,
    start_ticks: u64,
    count: u32,
) -> Result<(Option<Cores>, Option<&'static str>), crate::locale::Error> {
    send_request(stream, pid, |pid| cores_request(pid, start_ticks, count))?;
    let mut answer = [0; 3];
    let mut filled = 0;
    while filled < answer.len() {
        match stream.read(&mut answer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(crate::locale::error(UNANSWERED, &[])),
        }
    }
    match (filled, answer[0]) {
        (3, APPLIED) => Ok((
            Some(Cores {
                held: answer[1],
                most: answer[2],
            }),
            None,
        )),
        (3, UNAVAILABLE) => Ok((None, Some(cores_reason(UNAVAILABLE)))),
        (3, refused) => Err(crate::locale::error(cores_reason(refused), &[])),
        // A broker from before dedicated cores reads a request it does not
        // know as one it could not understand, in a priority answer's one
        // byte.
        (1, MALFORMED) => Ok((None, Some(OLDER_SEEDDESK))),
        _ => Err(crate::locale::error(UNANSWERED, &[])),
    }
}

const OLDER_SEEDDESK: &str = "Restart SeedDesk to give a program cores of its own.";

/// The request as the broker reads it: the magic, then the process number,
/// its start ticks and the number of cores, each little-endian.
fn cores_request(pid: u32, start_ticks: u64, count: u32) -> [u8; 20] {
    encode_request(CORES_REQUEST_MAGIC, pid, start_ticks, count.to_le_bytes())
}

fn cores_reason(answer: u8) -> &'static str {
    match answer {
        NOT_YOURS => {
            "It runs as another account, and SeedDesk gives cores only to your own programs."
        }
        BACKGROUND_WORK => {
            "It is part of SeedDesk's background work, which runs on the cores the desktop leaves it."
        }
        NOT_THAT_MANY => "Fewer cores than that are free.",
        UNAVAILABLE => "This computer has no cores to spare for one program.",
        other => reason(other),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cores_request, exchange, exchange_cores, request, Cores, Priority, BACKGROUND_WORK,
        NOT_THAT_MANY, NOT_YOURS, OLDER_SEEDDESK, UNANSWERED,
    };
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::thread;

    #[test]
    fn high_normal_and_low_are_the_nicenesses_the_menu_offers() {
        assert_eq!(Priority::High.nice(), -10);
        assert_eq!(Priority::Normal.nice(), 0);
        assert_eq!(Priority::Low.nice(), 10);
        for priority in [Priority::High, Priority::Normal, Priority::Low] {
            assert_eq!(Priority::of(priority.nice()), Some(priority));
        }
        assert_eq!(Priority::of(5), None);
        assert_eq!(Priority::of(-20), None);
        assert_eq!(Priority::of(19), None);
        assert_eq!(Priority::Low.label(), "Low priority");
        assert_eq!(Priority::Low.words(), "low priority");
        assert_eq!(Priority::High.label(), "High priority");
        assert_eq!(Priority::Normal.words(), "normal priority");
    }

    #[test]
    fn the_request_is_laid_out_as_the_broker_reads_it() {
        let bytes = request(4242, 0x0102_0304_0506_0708, -10);
        assert_eq!(&bytes[..4], b"SDP1");
        assert_eq!(&bytes[4..8], &4242_u32.to_le_bytes());
        assert_eq!(&bytes[8..16], &0x0102_0304_0506_0708_u64.to_le_bytes());
        assert_eq!(&bytes[16..], &(-10_i32).to_le_bytes());
    }

    fn broker(answer: u8) -> (UnixStream, thread::JoinHandle<[u8; 20]>) {
        let (window, mut broker) = UnixStream::pair().expect("a connection");
        let served = thread::spawn(move || {
            let mut request = [0; 20];
            broker.read_exact(&mut request).expect("a whole request");
            broker.write_all(&[answer]).expect("the answer");
            request
        });
        (window, served)
    }

    #[test]
    fn the_broker_is_asked_for_exactly_the_chosen_process() {
        let (mut window, served) = broker(1);
        exchange(&mut window, 77, 12_345, Priority::High).expect("the broker said it was done");
        assert_eq!(
            served.join().expect("the broker answered"),
            request(77, 12_345, -10)
        );
    }

    #[test]
    fn a_refusal_is_explained_in_words() {
        let (mut window, served) = broker(NOT_YOURS);
        let refused =
            exchange(&mut window, 77, 1, Priority::High).expect_err("another account's process");
        assert!(refused.contains("another account"), "{refused:?}");
        served.join().expect("the broker answered");

        let (mut window, served) = broker(BACKGROUND_WORK);
        let refused = exchange(&mut window, 77, 1, Priority::Normal).expect_err("background work");
        assert!(refused.contains("background work"), "{refused:?}");
        served.join().expect("the broker answered");
    }

    #[test]
    fn a_broker_that_hangs_up_did_not_answer() {
        let (mut window, broker) = UnixStream::pair().expect("a connection");
        broker
            .shutdown(std::net::Shutdown::Both)
            .expect("the broker hangs up");
        assert_eq!(
            exchange(&mut window, 77, 1, Priority::High).expect_err("no answer"),
            UNANSWERED
        );
    }

    #[test]
    fn a_process_number_that_names_no_process_is_never_sent() {
        let (mut window, broker) = UnixStream::pair().expect("a connection");
        let refused = exchange(&mut window, -1, 1, Priority::High).expect_err("no such process");
        assert!(refused.contains("does not name one process"), "{refused:?}");
        broker
            .set_nonblocking(true)
            .expect("the broker side can be looked at");
        let mut nothing = [0; 1];
        assert!(
            (&broker).read(&mut nothing).is_err(),
            "nothing reached the broker"
        );
    }

    fn cores_broker(answer: Vec<u8>) -> (UnixStream, thread::JoinHandle<[u8; 20]>) {
        let (window, mut broker) = UnixStream::pair().expect("a connection");
        let served = thread::spawn(move || {
            let mut request = [0; 20];
            broker.read_exact(&mut request).expect("a whole request");
            broker.write_all(&answer).expect("the answer");
            request
        });
        (window, served)
    }

    #[test]
    fn a_request_for_cores_is_laid_out_as_the_broker_reads_it() {
        let bytes = cores_request(4242, 0x0102_0304_0506_0708, 4);
        assert_eq!(&bytes[..4], b"SDC1");
        assert_eq!(&bytes[4..8], &4242_u32.to_le_bytes());
        assert_eq!(&bytes[8..16], &0x0102_0304_0506_0708_u64.to_le_bytes());
        assert_eq!(&bytes[16..], &4_u32.to_le_bytes());
        assert_eq!(
            &cores_request(1, 1, u32::MAX)[16..],
            &[0xff; 4],
            "asking only"
        );
    }

    #[test]
    fn the_broker_says_how_many_cores_a_process_has_and_could_have() {
        let (mut window, served) = cores_broker(vec![1, 4, 8]);
        assert_eq!(
            exchange_cores(&mut window, 77, 9, 4),
            Ok(Cores { held: 4, most: 8 })
        );
        assert_eq!(served.join().expect("served"), cores_request(77, 9, 4));
    }

    #[test]
    fn a_refused_dedication_says_why() {
        let (mut window, served) = cores_broker(vec![NOT_THAT_MANY, 0, 2]);
        assert_eq!(
            exchange_cores(&mut window, 77, 9, 4),
            Err("Fewer cores than that are free.".to_owned().into())
        );
        served.join().expect("served");
        let (mut window, served) = cores_broker(vec![BACKGROUND_WORK, 0, 0]);
        let refused = exchange_cores(&mut window, 77, 9, 1).expect_err("background work");
        assert!(refused.contains("background work"), "{refused:?}");
        served.join().expect("served");
    }

    #[test]
    fn a_seeddesk_from_before_dedicated_cores_asks_for_a_restart() {
        let (mut window, served) = cores_broker(vec![5]);
        assert_eq!(
            exchange_cores(&mut window, 77, 9, 2),
            Err(OLDER_SEEDDESK.to_owned().into())
        );
        served.join().expect("served");
        let (mut window, served) = cores_broker(vec![1, 4]);
        assert_eq!(
            exchange_cores(&mut window, 77, 9, 2),
            Err(UNANSWERED.to_owned().into()),
            "half an answer is none"
        );
        served.join().expect("served");
    }
}
