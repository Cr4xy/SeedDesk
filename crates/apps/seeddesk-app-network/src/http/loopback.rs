//! Clockless loopback test server that records requests, repeats its last reply when exhausted, and
//! closes its listener on drop. Silence and trickling replies stall or drip bytes indefinitely so
//! only the client's timeout ends the exchange without loaded-machine timer races.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::wait::{first_ready, Flag, Forever, Interest, Once};

/// Must be short relative to client timeouts so non-timing-out clients keep reading, yet long
/// enough that a promised trickle takes minutes to send.
const TRICKLE: Duration = Duration::from_millis(5);

/// A TLS record header: a handshake record of the TLS 1.2 framing every
/// version uses on the wire, promising [`TLS_RECORD_LENGTH`] bytes.
const TLS_RECORD: [u8; 5] = [0x16, 0x03, 0x03, 0x40, 0x00];

/// The length [`TLS_RECORD`] promises: the largest a record may have.
const TLS_RECORD_LENGTH: usize = 0x4000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    way: Way,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Closing,
    KeptOpen,
    Silent,
    TricklingHead,
    TricklingBody(usize),
}

impl Reply {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
            way: Way::Closing,
        }
    }

    pub fn json(status: u16, body: &str) -> Self {
        Self::new(status, body).header("Content-Type", "application/json")
    }

    pub fn redirect(status: u16, location: &str) -> Self {
        Self::new(status, "").header("Location", location)
    }

    /// No reply at all: the connection is held open, unanswered, until the
    /// server stops.
    pub fn silence() -> Self {
        Self {
            way: Way::Silent,
            ..Self::new(0, "")
        }
    }

    /// A success whose head never ends: the status line, then one header's
    /// value a byte at a time, for as long as the server runs.
    pub fn trickling_head() -> Self {
        Self {
            way: Way::TricklingHead,
            ..Self::new(200, "")
        }
    }

    /// A success promising a body of `length` bytes, whole head first, then
    /// the body a byte at a time; its last byte is never sent, and the
    /// connection is held unanswered from there until the server stops.
    pub fn trickling_body(length: usize) -> Self {
        Self {
            way: Way::TricklingBody(length),
            ..Self::new(200, "")
        }
    }

    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    #[must_use]
    pub fn kept_open(mut self) -> Self {
        self.way = Way::KeptOpen;
        self
    }

    fn written(&self) -> Vec<u8> {
        let mut written = format!("HTTP/1.1 {} Reply\r\n", self.status);
        for (name, value) in &self.headers {
            written.push_str(&format!("{name}: {value}\r\n"));
        }
        match self.way {
            Way::TricklingHead => written.push_str("X-Trickle: "),
            Way::TricklingBody(length) => written.push_str(&format!(
                "Content-Length: {length}\r\nConnection: close\r\n\r\n"
            )),
            Way::KeptOpen => {
                written.push_str(&format!("Content-Length: {}\r\n\r\n", self.body.len()));
            }
            Way::Closing | Way::Silent => written.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n",
                self.body.len()
            )),
        }
        let mut written = written.into_bytes();
        written.extend_from_slice(&self.body);
        written
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub method: String,
    /// The path and query, as the request line has them.
    pub path: String,
    /// Every header in the order sent, each name in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Which connection it came on: the server numbers them from 0 in the
    /// order it accepted them, so two requests with the same number came on
    /// one connection the client kept.
    pub connection: usize,
}

impl Asked {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers_named(name).next()
    }

    pub fn headers_named<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a str> + 'a {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .filter(move |(sent, _)| *sent == name)
            .map(|(_, value)| value.as_str())
    }

    #[must_use]
    pub fn form(&self) -> Vec<(String, String)> {
        String::from_utf8_lossy(&self.body)
            .split('&')
            .filter_map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (!name.is_empty()).then(|| (form_decoded(name), form_decoded(value)))
            })
            .collect()
    }
}

fn form_decoded(text: &str) -> String {
    let text = text.as_bytes();
    let mut bytes = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let byte = text[at];
        let escaped = match text.get(at + 1..at + 3) {
            Some([high, low]) if byte == b'%' => {
                let digit = |byte: &u8| char::from(*byte).to_digit(16);
                digit(high)
                    .zip(digit(low))
                    .and_then(|(high, low)| u8::try_from(high * 16 + low).ok())
            }
            _ => None,
        };
        if let Some(escaped) = escaped {
            bytes.push(escaped);
            at += 3;
        } else {
            bytes.push(if byte == b'+' { b' ' } else { byte });
            at += 1;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub struct Server {
    port: u16,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    replies: Vec<Reply>,
    tls: bool,
    book: Mutex<Book>,
    stop: Flag,
}

#[derive(Default)]
struct Book {
    asked: Vec<Asked>,
    given: usize,
}

impl Server {
    #[must_use]
    pub fn start(replies: Vec<Reply>) -> Self {
        assert!(!replies.is_empty(), "a server needs a reply to give");
        Self::serving(replies, false)
    }

    /// Waits for a TLS ClientHello then trickles an incomplete max-length TLS handshake record
    /// forever; `url()` uses `https` and `asked()` records nothing.
    #[must_use]
    pub fn trickling_tls() -> Self {
        Self::serving(Vec::new(), true)
    }

    fn serving(replies: Vec<Reply>, tls: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        listener
            .set_nonblocking(true)
            .expect("a listener that does not block");
        let port = listener.local_addr().expect("the port's address").port();
        let shared = Arc::new(Shared {
            replies,
            tls,
            book: Mutex::new(Book::default()),
            stop: Flag::new().expect("a flag to stop the server by"),
        });
        let thread = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || serve(&listener, &shared))
        };
        Self {
            port,
            shared,
            thread: Some(thread),
        }
    }

    /// The address of `path` on this server; `path` starts with `/`.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        let scheme = if self.shared.tls { "https" } else { "http" };
        format!("{scheme}://127.0.0.1:{}{path}", self.port)
    }

    #[must_use]
    pub fn asked(&self) -> Vec<Asked> {
        self.shared.book().asked.clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stop.raise();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shared {
    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answer(&self, asked: Asked) -> Reply {
        let mut book = self.book();
        book.asked.push(asked);
        let reply = self.replies[book.given.min(self.replies.len() - 1)].clone();
        book.given += 1;
        reply
    }
}

/// Spawns one thread per connection so held or trickling connections do not block others, then
/// joins all threads on stop.
fn serve(listener: &TcpListener, shared: &Arc<Shared>) {
    let mut conversations = Vec::new();
    loop {
        let waited = [
            (listener.as_fd(), Interest::Readable),
            (shared.stop.as_fd(), Interest::Readable),
        ];
        match first_ready(&waited, &Forever) {
            Ok(Some(0)) => {}
            Ok(Some(_)) | Err(_) => break,
            Ok(None) => continue,
        }
        if shared.stop.is_raised() {
            break;
        }
        let Ok((connection, _)) = listener.accept() else {
            continue;
        };
        if connection.set_nonblocking(false).is_err() {
            continue;
        }
        let number = conversations.len();
        let shared = Arc::clone(shared);
        conversations.push(std::thread::spawn(move || {
            converse(connection, number, &shared);
        }));
    }
    for conversation in conversations {
        let _ = conversation.join();
    }
}

fn converse(mut connection: TcpStream, number: usize, shared: &Shared) {
    let stop = &shared.stop;
    if shared.tls {
        // A TLS client speaks first: its hello is waited for and read, never
        // understood, and the record answering it never ends.
        if readable(&connection, stop) && matches!(connection.read(&mut [0_u8; 4096]), Ok(1..)) {
            trickle(&mut connection, &TLS_RECORD, TLS_RECORD_LENGTH - 1, stop);
        }
        return;
    }
    while let Some(request) = request(&mut connection, number, stop) {
        let reply = shared.answer(request);
        match reply.way {
            Way::KeptOpen => {
                if connection.write_all(&reply.written()).is_err() {
                    return;
                }
            }
            Way::Closing => {
                let _ = connection.write_all(&reply.written());
                return;
            }
            Way::Silent => {
                hold(stop);
                return;
            }
            Way::TricklingHead => {
                trickle(&mut connection, &reply.written(), usize::MAX, stop);
                return;
            }
            Way::TricklingBody(length) => {
                trickle(
                    &mut connection,
                    &reply.written(),
                    length.saturating_sub(1),
                    stop,
                );
                return;
            }
        }
    }
}

fn trickle(connection: &mut TcpStream, preface: &[u8], count: usize, stop: &Flag) {
    if connection.write_all(preface).is_err() {
        return;
    }
    // Neither a CR nor a LF, so a trickled head never ends; inside a TLS
    // record any byte is as good as another.
    let byte = *b"a";
    for _ in 0..count {
        match first_ready(&[(stop.as_fd(), Interest::Readable)], &Once::after(TRICKLE)) {
            Ok(None) => {}
            Ok(Some(_)) | Err(_) => return,
        }
        if connection.write_all(&byte).is_err() {
            return;
        }
    }
    hold(stop);
}

fn hold(stop: &Flag) {
    let _ = first_ready(&[(stop.as_fd(), Interest::Readable)], &Forever);
}

fn readable(connection: &TcpStream, stop: &Flag) -> bool {
    let waited = [
        (connection.as_fd(), Interest::Readable),
        (stop.as_fd(), Interest::Readable),
    ];
    matches!(first_ready(&waited, &Forever), Ok(Some(0)))
}

fn request(connection: &mut TcpStream, number: usize, stop: &Flag) -> Option<Asked> {
    let mut read = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut whole = None;
    loop {
        if whole.is_none() {
            if let Some(end) = read.windows(4).position(|window| window == b"\r\n\r\n") {
                let length = head(&read[..end])
                    .2
                    .iter()
                    .find(|(name, _)| name == "content-length")
                    .and_then(|(_, value)| value.parse::<usize>().ok())
                    .unwrap_or(0);
                whole = Some((end, end + 4 + length));
            }
        }
        if let Some((end, length)) = whole {
            if read.len() >= length {
                let (method, path, headers) = head(&read[..end]);
                return Some(Asked {
                    method,
                    path,
                    headers,
                    body: read[end + 4..length].to_vec(),
                    connection: number,
                });
            }
        }
        if !readable(connection, stop) {
            return None;
        }
        match connection.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(count) => read.extend_from_slice(&chunk[..count]),
        }
    }
}

fn head(head: &[u8]) -> (String, String, Vec<(String, String)>) {
    let head = String::from_utf8_lossy(head);
    let mut lines = head.split("\r\n");
    let mut line = lines.next().unwrap_or_default().split(' ');
    let method = line.next().unwrap_or_default().to_owned();
    let path = line.next().unwrap_or_default().to_owned();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    (method, path, headers)
}

#[cfg(test)]
mod tests {
    use super::{form_decoded, Asked, Reply};

    #[test]
    fn a_form_body_is_read_back_field_by_field() {
        let asked = Asked {
            method: "POST".to_owned(),
            path: "/token".to_owned(),
            headers: vec![("content-type".to_owned(), "x".to_owned())],
            body: b"client_id=abc&scope=imap+offline_access&code=a%26b%3Dc&empty=&=nameless&flag"
                .to_vec(),
            connection: 0,
        };
        assert_eq!(
            asked.form(),
            [
                ("client_id".to_owned(), "abc".to_owned()),
                ("scope".to_owned(), "imap offline_access".to_owned()),
                ("code".to_owned(), "a&b=c".to_owned()),
                ("empty".to_owned(), String::new()),
                ("flag".to_owned(), String::new()),
            ]
        );
        assert_eq!(asked.header("Content-Type"), Some("x"));
        assert_eq!(form_decoded("100%"), "100%");
        assert_eq!(form_decoded("Pr%C3%BCfung"), "Prüfung");
    }

    #[test]
    fn a_reply_says_whether_its_connection_stays_and_what_a_trickle_promises() {
        let closing = String::from_utf8(Reply::new(200, "body").written()).unwrap();
        assert!(closing.ends_with("Content-Length: 4\r\nConnection: close\r\n\r\nbody"));
        let kept = String::from_utf8(Reply::new(200, "body").kept_open().written()).unwrap();
        assert!(kept.ends_with("Content-Length: 4\r\n\r\nbody"), "{kept:?}");
        let head = String::from_utf8(Reply::trickling_head().written()).unwrap();
        assert!(head.starts_with("HTTP/1.1 200 "));
        assert!(!head.contains("\r\n\r\n"), "a trickled head never ends");
        let body = String::from_utf8(Reply::trickling_body(1024).written()).unwrap();
        assert!(body.ends_with("Content-Length: 1024\r\nConnection: close\r\n\r\n"));
        assert_eq!(
            usize::from(super::TLS_RECORD[3]) << 8 | usize::from(super::TLS_RECORD[4]),
            super::TLS_RECORD_LENGTH
        );
    }
}
