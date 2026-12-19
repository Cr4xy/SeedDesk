//! Shared HTTP client reusing connections per app under a whole-exchange deadline (including body
//! reads) and size cap.
//! Uses rustls/webpki (no OpenSSL), disables cookies and decompression
//! (`seeddesk_app_media::deflate`), and gates behind `http` to keep unused lockfiles clean.

use std::fmt;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use ureq::ResponseExt;

mod deadline;
#[cfg(any(test, feature = "test-support"))]
pub mod loopback;
#[cfg(test)]
mod proxy_tests;
mod proxy_transport;

/// How long one exchange is waited for unless the client or the request says
/// otherwise: connection, request and answer together.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// The most an answer may be unless the client or the request says otherwise.
/// The documents an app asks a service for are kilobytes; this is far past
/// them and a stop for a service having a very bad day.
pub const LIMIT: u64 = 4 * 1024 * 1024;

pub type Answer<T> = Result<T, Failure>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Nothing answered: no network, no such host, no connection, no TLS, a
    /// malformed address, too many redirects, or a connection that broke
    /// before the answer was whole. The text says which, for a developer.
    Unreachable(String),
    TimedOut,
    Refused(u16),
    /// The answer was larger than the request allows, and this is the limit
    /// it passed.
    TooLarge(u64),
    /// The answer arrived whole and could not be read as what was asked for:
    /// text that is not UTF-8, or JSON that is not the document expected. The
    /// text says why, for a developer.
    Unreadable(String),
}

impl Failure {
    #[must_use]
    pub const fn is_not_found(&self) -> bool {
        matches!(self, Self::Refused(404 | 410))
    }

    fn of(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Timeout(_) => Self::TimedOut,
            other => Self::Unreachable(other.to_string()),
        }
    }
}

/// Written to follow the name of what was asked, as in `weather: a weather
/// service did not answer in time`.
impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(detail) => write!(formatter, "could not be reached: {detail}"),
            Self::TimedOut => formatter.write_str("did not answer in time"),
            Self::Refused(status) => write!(formatter, "refused with status {status}"),
            Self::TooLarge(limit) => write!(formatter, "answered with more than {limit} bytes"),
            Self::Unreadable(detail) => {
                write!(formatter, "answered with something unreadable: {detail}")
            }
        }
    }
}

impl std::error::Error for Failure {}

/// Snapshots account proxy preferences at construction (new clients needed for changes); unreadable
/// preferences fail closed.
#[derive(Clone, Debug)]
pub struct Client {
    agent: ureq::Agent,
    patience: Duration,
    limit: u64,
    proxy_error: Option<crate::proxy::ProxyError>,
}

#[derive(Clone, Debug)]
#[must_use = "a client is made only by `build`"]
pub struct Builder {
    user_agent: String,
    accept: Option<String>,
    patience: Duration,
    limit: u64,
    redirects: Option<u32>,
    #[cfg(feature = "test-support")]
    fixture_tls: bool,
}

/// HTTP to a service in this process's network namespace. The local
/// endpoint never follows redirects or sends requests to the account proxy.
#[derive(Clone, Debug)]
pub struct LocalService {
    client: Client,
    port: u16,
}

impl LocalService {
    pub fn get(&self, path: &str) -> Request<'_> {
        self.client
            .get(&format!("http://127.0.0.1:{}/{}", self.port, path))
    }
    pub fn post(&self, path: &str) -> Request<'_> {
        self.client
            .post(&format!("http://127.0.0.1:{}/{}", self.port, path))
    }
}

impl Builder {
    /// Connect only to the specified local port, even when a proxy is configured.
    pub fn local_service(self, port: u16) -> LocalService {
        LocalService {
            client: self
                .redirects(0)
                .build_with_proxy(Ok(crate::proxy::Preference::Direct), None),
            port,
        }
    }

    /// How long each request is waited for, connection and all, unless the
    /// request says otherwise. [`PATIENCE`] when this is not called.
    pub fn patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    /// The most each answer may be, unless the request says otherwise.
    /// [`LIMIT`] when this is not called.
    pub fn limit(mut self, bytes: u64) -> Self {
        self.limit = bytes;
        self
    }

    /// What every request says it accepts, unless the request says otherwise.
    /// `*/*` when this is not called.
    pub fn accept(mut self, accept: &str) -> Self {
        self.accept = Some(accept.to_owned());
        self
    }

    /// The most redirects one request follows before it is given up on as
    /// unreachable. Ten when this is not called.
    pub fn redirects(mut self, most: u32) -> Self {
        self.redirects = Some(most);
        self
    }

    #[must_use]
    pub fn build(self) -> Client {
        let preference = crate::proxy::Store::of_session()
            .and_then(|store| store.load())
            .map(|snapshot| snapshot.preference());
        self.build_with_proxy(preference, ureq::Proxy::try_from_env())
    }

    /// Test-only fixture bypassing proxy prefs and cert validation (loopback proxy only) so local
    /// certs never depend on wall-clock validity.
    #[doc(hidden)]
    #[cfg(feature = "test-support")]
    pub fn proxy_protocol_fixture(
        mut self,
        endpoint: crate::proxy::Endpoint,
    ) -> Result<Client, crate::proxy::ProxyError> {
        let uri: ureq::http::Uri = endpoint
            .as_str()
            .parse()
            .map_err(|_| crate::proxy::ProxyError::Endpoint)?;
        let host = uri
            .host()
            .unwrap_or_default()
            .trim_start_matches('[')
            .trim_end_matches(']');
        if !host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
        {
            return Err(crate::proxy::ProxyError::Endpoint);
        }
        self.fixture_tls = true;
        Ok(self.build_with_proxy(
            Ok(crate::proxy::Preference::Manual {
                http: Some(endpoint.clone()),
                https: Some(endpoint),
                bypass: Vec::new(),
            }),
            None,
        ))
    }

    fn config(&self, proxy: Option<ureq::Proxy>) -> ureq::config::Config {
        let mut config = ureq::Agent::config_builder()
            .user_agent(self.user_agent.clone())
            .http_status_as_error(false)
            .timeout_global(Some(self.patience))
            .proxy(proxy);
        if let Some(accept) = &self.accept {
            config = config.accept(accept.clone());
        }
        if let Some(most) = self.redirects {
            config = config.max_redirects(most);
        }
        #[cfg(feature = "test-support")]
        if self.fixture_tls {
            config = config.tls_config(
                ureq::tls::TlsConfig::builder()
                    .disable_verification(true)
                    .build(),
            );
        }
        config.build()
    }

    // Explicit inputs keep tests independent of the host's proxy environment
    // and account files; production always loads the account snapshot above.
    fn build_with_proxy(
        self,
        preference: Result<crate::proxy::Preference, crate::proxy::ProxyError>,
        environment: Option<ureq::Proxy>,
    ) -> Client {
        let proxy_error = preference.as_ref().err().copied();
        let agent = match preference {
            Ok(crate::proxy::Preference::Environment) => deadline::agent(self.config(environment)),
            Ok(preference @ crate::proxy::Preference::Manual { .. }) => {
                proxy_transport::agent(&self, preference)
            }
            _ => deadline::agent(self.config(None)),
        };
        Client {
            agent,
            patience: self.patience,
            limit: self.limit,
            proxy_error,
        }
    }
}

impl Client {
    /// Creates a client with default patience and limit. `user_agent` should follow
    /// `SeedDesk-<App>/<version>`;
    /// no other machine or user details are sent.
    #[must_use]
    pub fn new(user_agent: &str) -> Self {
        Self::builder(user_agent).build()
    }

    pub fn builder(user_agent: &str) -> Builder {
        Builder {
            user_agent: user_agent.to_owned(),
            accept: None,
            patience: PATIENCE,
            limit: LIMIT,
            redirects: None,
            #[cfg(feature = "test-support")]
            fixture_tls: false,
        }
    }

    pub fn get(&self, url: &str) -> Request<'_> {
        self.request(Method::Get, url)
    }

    pub fn post(&self, url: &str) -> Request<'_> {
        self.request(Method::Post, url)
    }

    fn request(&self, method: Method, url: &str) -> Request<'_> {
        Request {
            client: self,
            method,
            url: url.to_owned(),
            headers: Vec::new(),
            patience: self.patience,
            limit: self.limit,
            body: Body::Empty,
            download_wait: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Method {
    Get,
    Post,
}

#[derive(Clone, Debug)]
enum Body {
    Empty,
    Text(String),
    Form(Vec<(String, String)>),
}

#[derive(Clone, Debug)]
#[must_use = "a request is made only when it is sent"]
pub struct Request<'a> {
    client: &'a Client,
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    patience: Duration,
    limit: u64,
    body: Body,
    download_wait: Option<Duration>,
}

impl Request<'_> {
    /// Additionally bound the wait for a download to start and for each
    /// successive read in [`Response::save`]. A large file may take hours,
    /// but a stalled connection should let the person retry much sooner.
    pub fn download_wait(mut self, wait: Duration) -> Self {
        self.download_wait = Some(wait);
        self
    }

    /// The same request with one more header. A header the client states
    /// itself — the user agent, what is accepted — is replaced by this one.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn accept(self, accept: &str) -> Self {
        self.header("accept", accept)
    }

    pub fn user_agent(self, user_agent: &str) -> Self {
        self.header("user-agent", user_agent)
    }

    pub fn patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    pub fn limit(mut self, bytes: u64) -> Self {
        self.limit = bytes;
        self
    }

    /// The body of a `POST`, already written as JSON. A `GET` sends no body.
    pub fn json_body(mut self, json: impl Into<String>) -> Self {
        self.body = Body::Text(json.into());
        self.header("content-type", "application/json")
    }

    /// The body of a `POST`, as the fields of a form. A `GET` sends no body.
    pub fn form(mut self, fields: &[(&str, &str)]) -> Self {
        self.body = Body::Form(
            fields
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        );
        self
    }

    /// Sends the request and returns `Response` regardless of HTTP status, with its body unread
    /// (bounded by the request's limit).
    /// Fails with `Unreachable` or `TimedOut` if no response arrives.
    pub fn send(self) -> Answer<Response> {
        if let Some(error) = self.client.proxy_error {
            return Err(Failure::Unreachable(error.to_string()));
        }
        // The whole exchange, the answer's body included, keeps to one
        // deadline from here; a patience too long to have one has none.
        let deadline = Instant::now().checked_add(self.patience);
        let _within = deadline::Within::enter(download_deadline(deadline, self.download_wait));
        let agent = &self.client.agent;
        let exchanged = match self.method {
            Method::Get => {
                let mut request = agent.get(&self.url);
                for (name, value) in &self.headers {
                    request = request.header(name.as_str(), value.as_str());
                }
                request
                    .config()
                    .timeout_global(Some(self.patience))
                    .build()
                    .call()
            }
            Method::Post => {
                let mut request = agent.post(&self.url);
                for (name, value) in &self.headers {
                    request = request.header(name.as_str(), value.as_str());
                }
                let request = request.config().timeout_global(Some(self.patience)).build();
                match self.body {
                    Body::Empty => request.send_empty(),
                    Body::Text(text) => request.send(text),
                    Body::Form(fields) => request.send_form(
                        fields
                            .iter()
                            .map(|(name, value)| (name.as_str(), value.as_str())),
                    ),
                }
            }
        };
        exchanged.map_err(Failure::of).map(|inner| Response {
            inner,
            limit: self.limit,
            download_wait: self.download_wait,
            deadline,
        })
    }

    pub fn text(self) -> Answer<String> {
        self.send()?.successful()?.text()
    }

    pub fn bytes(self) -> Answer<Vec<u8>> {
        self.send()?.successful()?.bytes()
    }

    pub fn json<T: DeserializeOwned>(self) -> Answer<T> {
        self.send()?.successful()?.json()
    }
}

#[derive(Debug)]
pub struct Response {
    inner: ureq::http::Response<ureq::Body>,
    limit: u64,
    deadline: Option<Instant>,
    download_wait: Option<Duration>,
}

fn download_deadline(deadline: Option<Instant>, wait: Option<Duration>) -> Option<Instant> {
    match wait.and_then(|span| Instant::now().checked_add(span)) {
        Some(next) => Some(deadline.map_or(next, |end| end.min(next))),
        None => deadline,
    }
}

impl Response {
    #[must_use]
    pub fn status(&self) -> u16 {
        self.inner.status().as_u16()
    }

    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.inner.status().is_success()
    }

    /// Returns `Ok(self)` if the status is 2xx, or `Err(Failure::Refused(status))` without reading
    /// the body.
    pub fn successful(self) -> Answer<Self> {
        if self.succeeded() {
            Ok(self)
        } else {
            Err(Failure::Refused(self.status()))
        }
    }

    /// Where the answer came from: the address asked, or where its redirects
    /// led.
    #[must_use]
    pub fn url(&self) -> String {
        self.inner.get_uri().to_string()
    }

    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.inner.headers().get(name)?.to_str().ok()
    }

    #[must_use]
    pub fn content_type(&self) -> &str {
        self.header("content-type").unwrap_or_default()
    }

    pub fn bytes(mut self) -> Answer<Vec<u8>> {
        let _within = deadline::Within::enter(self.deadline);
        let limit = self.limit;
        // The reader lets a body of exactly the limit end and refuses the
        // first byte past it.
        self.inner
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|error| match error {
                ureq::Error::BodyExceedsLimit(_) => Failure::TooLarge(limit),
                other => Failure::of(other),
            })
    }

    /// Streams the body to `out` without buffering, calling `progress` with cumulative bytes
    /// written after each chunk under the request's limit and patience.
    /// Outer `Err` is a local `out` write failure; inner `Err` is an HTTP `Failure`.
    pub fn save(
        mut self,
        out: &mut impl std::io::Write,
        mut progress: impl FnMut(u64),
    ) -> std::io::Result<Answer<u64>> {
        use std::io::Read as _;
        let _within = deadline::Within::enter(self.deadline);
        let limit = self.limit;
        let mut reader = self.inner.body_mut().with_config().limit(limit).reader();
        let mut piece = vec![0; 64 * 1024];
        let mut written = 0u64;
        loop {
            let _read =
                deadline::Within::enter(download_deadline(self.deadline, self.download_wait));
            let read = match reader.read(&mut piece) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                    return Ok(Err(Failure::TimedOut));
                }
                Err(error) => {
                    return Ok(Err(match ureq::Error::from(error) {
                        ureq::Error::BodyExceedsLimit(_) => Failure::TooLarge(limit),
                        ureq::Error::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                            Failure::TimedOut
                        }
                        other => Failure::of(other),
                    }));
                }
            };
            written += read as u64;
            out.write_all(&piece[..read])?;
            progress(written);
        }
        Ok(Ok(written))
    }

    pub fn text(self) -> Answer<String> {
        String::from_utf8(self.bytes()?)
            .map_err(|_| Failure::Unreadable("the answer is not UTF-8 text".to_owned()))
    }

    pub fn json<T: DeserializeOwned>(self) -> Answer<T> {
        serde_json::from_slice(&self.bytes()?)
            .map_err(|error| Failure::Unreadable(error.to_string()))
    }
}

/// Percent-encodes everything outside the RFC unreserved set (spaces as `%20`), safe for a query
/// parameter value or a single path segment.
#[must_use]
pub fn escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                escaped.push(char::from(byte));
            }
            _ => escaped.push_str(&format!("%{byte:02X}")),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::loopback::{Reply, Server};
    use super::{escaped, Answer, Client, Failure, LIMIT, PATIENCE};
    use crate::wait;

    /// Long enough that only a hang trips it. Every outcome below is decided
    /// by what the server says, never by the clock.
    const HANG: Duration = Duration::from_secs(600);

    fn client() -> Client {
        Client::builder("SeedDesk-Test/0.1").patience(HANG).build()
    }

    #[test]
    fn a_local_service_never_redirects_its_requests() {
        let elsewhere = Server::start(vec![Reply::new(200, "wrong")]);
        let server = Server::start(vec![
            Reply::new(200, "ready"),
            Reply::redirect(307, &elsewhere.url("/leak")),
        ]);
        let port = server
            .url("")
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .parse()
            .unwrap();
        let local = Client::builder("SeedDesk-Test/0.1")
            .patience(HANG)
            .local_service(port);
        assert_eq!(local.get("ready").text().unwrap(), "ready");
        let answer = local.post("ask").json_body("{}").send();
        assert!(!answer.is_ok_and(|reply| reply.succeeded()));
        assert!(elsewhere.asked().is_empty());
    }

    #[test]
    fn an_answer_is_read_as_text_bytes_or_json() {
        let server = Server::start(vec![
            Reply::new(200, "plain words"),
            Reply::new(200, vec![0, 1, 2, 255]),
            Reply::json(200, r#"{"answer": 42}"#),
        ]);
        let client = client();
        assert_eq!(
            client.get(&server.url("/text")).text(),
            Ok("plain words".to_owned())
        );
        assert_eq!(
            client.get(&server.url("/bytes")).bytes(),
            Ok(vec![0, 1, 2, 255])
        );
        let document: serde_json::Value = client
            .get(&server.url("/json"))
            .json()
            .expect("a JSON answer");
        assert_eq!(document["answer"], 42);
        let paths: Vec<String> = server.asked().into_iter().map(|asked| asked.path).collect();
        assert_eq!(paths, ["/text", "/bytes", "/json"]);
    }

    #[test]
    fn a_refusal_is_told_apart_from_an_answer_and_keeps_its_status() {
        let server = Server::start(vec![
            Reply::new(503, "busy"),
            Reply::new(404, "nothing here"),
            Reply::new(410, "gone"),
            Reply::json(400, r#"{"error": "slow_down"}"#),
        ]);
        let client = client();
        assert_eq!(
            client.get(&server.url("/")).text(),
            Err(Failure::Refused(503))
        );
        let not_found = client.get(&server.url("/")).bytes();
        assert_eq!(not_found, Err(Failure::Refused(404)));
        assert!(not_found.unwrap_err().is_not_found());
        assert!(client
            .get(&server.url("/"))
            .text()
            .unwrap_err()
            .is_not_found());
        assert!(!Failure::Refused(503).is_not_found());

        let response = client
            .post(&server.url("/token"))
            .send()
            .expect("an answer");
        assert_eq!(response.status(), 400);
        assert!(!response.succeeded());
        assert_eq!(response.content_type(), "application/json");
        let said: serde_json::Value = response.json().expect("the refusal's own words");
        assert_eq!(said["error"], "slow_down");
    }

    #[test]
    fn a_saved_answer_is_written_out_as_it_arrives_within_its_limit() {
        let body: Vec<u8> = (0..200_000u32).map(|at| (at % 251) as u8).collect();
        let server = Server::start(vec![
            Reply::new(200, body.clone()),
            Reply::new(200, vec![b'x'; 11]),
            Reply::new(404, "nothing here"),
        ]);
        let client = client();
        let mut out = Vec::new();
        let mut told = Vec::new();
        let saved = client
            .get(&server.url("/model"))
            .limit(200_000)
            .send()
            .expect("an answer")
            .save(&mut out, |written| told.push(written))
            .expect("memory takes every write");
        assert_eq!(saved, Ok(200_000));
        assert_eq!(out, body);
        assert!(told.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(told.last(), Some(&200_000));

        let mut out = Vec::new();
        assert_eq!(
            client
                .get(&server.url("/"))
                .limit(10)
                .send()
                .expect("an answer")
                .save(&mut out, |_| {})
                .expect("memory takes every write"),
            Err(Failure::TooLarge(10))
        );
        assert_eq!(
            client
                .get(&server.url("/"))
                .send()
                .and_then(super::Response::successful)
                .map(|_| ()),
            Err(Failure::Refused(404))
        );

        struct Full;
        impl std::io::Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("no space left"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let server = Server::start(vec![Reply::new(200, "some bytes")]);
        assert!(client
            .get(&server.url("/"))
            .send()
            .expect("an answer")
            .save(&mut Full, |_| {})
            .is_err());
    }

    #[test]
    fn an_answer_larger_than_the_limit_is_too_large_and_one_at_it_is_not() {
        let server = Server::start(vec![
            Reply::new(200, vec![b'x'; 10]),
            Reply::new(200, vec![b'x'; 11]),
            Reply::new(200, vec![b'x'; 11]),
        ]);
        let client = client();
        assert_eq!(
            client.get(&server.url("/")).limit(10).bytes(),
            Ok(vec![b'x'; 10])
        );
        assert_eq!(
            client.get(&server.url("/")).limit(10).text(),
            Err(Failure::TooLarge(10))
        );
        let small = Client::builder("SeedDesk-Test/0.1")
            .patience(HANG)
            .limit(10)
            .build();
        assert_eq!(
            small.get(&server.url("/")).bytes(),
            Err(Failure::TooLarge(10))
        );
    }

    #[test]
    fn an_answer_that_is_not_what_was_asked_for_is_unreadable() {
        let server = Server::start(vec![
            Reply::new(200, vec![b'a', 0xff, 0xfe]),
            Reply::new(200, "not json at all"),
        ]);
        let client = client();
        assert!(matches!(
            client.get(&server.url("/")).text(),
            Err(Failure::Unreadable(_))
        ));
        assert!(matches!(
            client.get(&server.url("/")).json::<serde_json::Value>(),
            Err(Failure::Unreadable(_))
        ));
    }

    #[test]
    fn nothing_listening_and_no_address_at_all_are_unreachable() {
        let client = client();
        // Nothing can listen on port zero, so nothing ever answers there.
        assert!(matches!(
            client.get("http://127.0.0.1:0/").text(),
            Err(Failure::Unreachable(_))
        ));
        assert!(matches!(
            client.get("not an address").text(),
            Err(Failure::Unreachable(_))
        ));
    }

    #[test]
    fn a_service_that_never_answers_runs_out_the_patience() {
        let server = Server::start(vec![Reply::silence()]);
        // However short, a patience is all a service that never answers can
        // meet: the outcome is the same on any machine.
        let short = Duration::from_millis(50);
        let client = client();
        assert_eq!(
            client.get(&server.url("/")).patience(short).text(),
            Err(Failure::TimedOut)
        );
        let impatient = Client::builder("SeedDesk-Test/0.1").patience(short).build();
        assert_eq!(
            impatient.post(&server.url("/")).send().map(|_| ()),
            Err(Failure::TimedOut)
        );
    }

    /// Patience for trickling-server tests: short enough to wait out, yet long beside the few-ms
    /// trickle interval so a non-compliant client keeps reading.
    const SHORT: Duration = Duration::from_millis(250);

    /// Join timeout for [`SHORT`]-patience tests: far past 250ms so only a real hang trips it, and
    /// far shorter than the multi-minute trickle if deadline enforcement breaks.
    const SCHEDULE: Duration = Duration::from_secs(60);

    /// What `ask` answers, asked on a thread of its own and waited for until
    /// [`SCHEDULE`] has passed: a request that a server keeps busy past its
    /// patience fails the test there rather than hanging the job.
    fn on_schedule<T: Send + 'static>(ask: impl FnOnce() -> T + Send + 'static) -> T {
        let until = Instant::now() + SCHEDULE;
        let asking = wait::spawn(std::thread::Builder::new(), ask).expect("a thread to ask on");
        let ended = asking
            .wait(&|| until.checked_duration_since(Instant::now()))
            .expect("a wait for the request");
        assert!(
            ended,
            "a request with a patience of {SHORT:?} was still going {SCHEDULE:?} after it was \
             asked: the server kept it busy past its patience"
        );
        asking.join().expect("a request that did not panic")
    }

    fn timed<T>(ask: impl FnOnce() -> T) -> (T, Duration) {
        let asked = Instant::now();
        let answer = ask();
        (answer, asked.elapsed())
    }

    fn ran_out_of_patience<T: std::fmt::Debug>((answer, took): (Answer<T>, Duration)) {
        assert!(
            matches!(answer, Err(Failure::TimedOut)),
            "a request a server kept busy past its patience: {answer:?}"
        );
        assert!(
            took >= SHORT,
            "the request gave up after {took:?}, before its patience of {SHORT:?}"
        );
    }

    #[test]
    fn a_service_that_trickles_its_head_runs_out_the_patience() {
        let server = Server::start(vec![Reply::trickling_head()]);
        let url = server.url("/");
        ran_out_of_patience(on_schedule(move || {
            timed(|| client().get(&url).patience(SHORT).text())
        }));
    }

    #[test]
    fn a_service_that_trickles_its_body_runs_out_the_patience() {
        // The body it promises is within the limit, so its size never ends
        // the exchange.
        let server = Server::start(vec![Reply::trickling_body(1024 * 1024)]);
        let url = server.url("/");
        let impatient = Client::builder("SeedDesk-Test/0.1").patience(SHORT).build();
        ran_out_of_patience(on_schedule(move || timed(|| impatient.get(&url).bytes())));
    }

    #[test]
    fn a_service_that_trickles_its_tls_handshake_runs_out_the_patience() {
        let server = Server::trickling_tls();
        let url = server.url("/");
        assert!(url.starts_with("https://"), "{url}");
        ran_out_of_patience(on_schedule(move || {
            timed(|| client().get(&url).patience(SHORT).send().map(|_| ()))
        }));
    }

    #[test]
    fn a_kept_connection_keeps_to_the_patience_of_the_request_using_it() {
        let server = Server::start(vec![
            Reply::new(200, "first").kept_open(),
            Reply::trickling_head(),
            Reply::new(200, "third"),
        ]);
        let client = client();
        assert_eq!(
            client.get(&server.url("/first")).text(),
            Ok("first".to_owned())
        );
        let (second, third) = (server.url("/second"), server.url("/third"));
        let (ran_out, after) = on_schedule(move || {
            let ran_out = timed(|| client.get(&second).patience(SHORT).text());
            // The next request on the same thread has all of its own
            // patience again, not what was left of the last one's.
            (ran_out, client.get(&third).text())
        });
        ran_out_of_patience(ran_out);
        assert_eq!(after, Ok("third".to_owned()));
        let asked = server.asked();
        assert_eq!(asked.len(), 3, "{asked:?}");
        assert_eq!(
            asked[1].connection, asked[0].connection,
            "the second request was asked on the connection the first one kept, \
             unless the machine stalled for longer than the client keeps one idle"
        );
    }

    #[test]
    fn a_redirect_is_followed_and_the_answer_says_where_it_came_from() {
        let server = Server::start(vec![
            Reply::redirect(302, "/moved"),
            Reply::new(200, "here").header("Content-Type", "text/plain; charset=utf-8"),
        ]);
        let response = client()
            .get(&server.url("/first"))
            .send()
            .expect("an answer");
        assert!(response.succeeded());
        assert_eq!(response.url(), server.url("/moved"));
        assert_eq!(response.content_type(), "text/plain; charset=utf-8");
        assert_eq!(
            response.header("Content-Type"),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(response.header("x-not-said"), None);
        assert_eq!(response.text(), Ok("here".to_owned()));

        let server = Server::start(vec![
            Reply::redirect(302, "/moved"),
            Reply::new(200, "here"),
        ]);
        let unfollowing = Client::builder("SeedDesk-Test/0.1")
            .patience(HANG)
            .redirects(0)
            .build();
        assert_ne!(
            unfollowing.get(&server.url("/first")).text(),
            Ok("here".to_owned())
        );
        assert_eq!(server.asked().len(), 1, "the redirect was not followed");
    }

    #[test]
    fn a_request_says_who_asks_what_it_accepts_and_what_it_sends() {
        let server = Server::start(vec![Reply::new(200, "")]);
        let client = Client::builder("SeedDesk-Test/0.1")
            .patience(HANG)
            .accept("application/feed+json")
            .build();
        client.get(&server.url("/plain")).bytes().expect("asked");
        client
            .get(&server.url("/override"))
            .user_agent("Mozilla/5.0")
            .accept("image/png")
            .header("x-client-name", "web")
            .bytes()
            .expect("asked");
        client
            .post(&server.url("/json"))
            .json_body(r#"{"query": "Quiet Harbour"}"#)
            .bytes()
            .expect("asked");
        client
            .post(&server.url("/form"))
            .form(&[("scope", "imap offline_access"), ("code", "a&b=c")])
            .bytes()
            .expect("asked");

        let asked = server.asked();
        assert_eq!(asked[0].method, "GET");
        assert_eq!(asked[0].header("user-agent"), Some("SeedDesk-Test/0.1"));
        assert_eq!(asked[0].header("accept"), Some("application/feed+json"));
        assert!(asked[0].body.is_empty());

        assert_eq!(asked[1].header("User-Agent"), Some("Mozilla/5.0"));
        assert_eq!(asked[1].header("accept"), Some("image/png"));
        assert_eq!(asked[1].header("x-client-name"), Some("web"));
        assert_eq!(
            asked[1].headers_named("user-agent").count(),
            1,
            "a request's own user agent replaces the client's"
        );

        assert_eq!(asked[2].method, "POST");
        assert_eq!(asked[2].header("content-type"), Some("application/json"));
        assert_eq!(asked[2].body, br#"{"query": "Quiet Harbour"}"#);

        assert_eq!(
            asked[3].header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            asked[3].form(),
            [
                ("scope".to_owned(), "imap offline_access".to_owned()),
                ("code".to_owned(), "a&b=c".to_owned()),
            ]
        );
    }

    #[test]
    fn the_shared_defaults_are_the_ones_documented() {
        assert_eq!(PATIENCE, Duration::from_secs(20));
        assert_eq!(LIMIT, 4 * 1024 * 1024);
    }

    #[test]
    fn every_failure_says_what_happened_after_the_name_of_what_was_asked() {
        for failure in [
            Failure::Unreachable("io: Connection refused".to_owned()),
            Failure::TimedOut,
            Failure::Refused(503),
            Failure::TooLarge(10),
            Failure::Unreadable("expected value".to_owned()),
        ] {
            let said = format!("a tide table {failure}");
            assert!(
                said.starts_with("a tide table ") && said.len() > 30,
                "{said}"
            );
        }
        assert_eq!(Failure::Refused(503).to_string(), "refused with status 503");
        assert_eq!(Failure::TimedOut.to_string(), "did not answer in time");
    }

    #[test]
    fn typed_text_survives_being_put_in_a_url() {
        assert_eq!(escaped("Oakfield"), "Oakfield");
        assert_eq!(escaped("Lower Mill Lane"), "Lower%20Mill%20Lane");
        assert_eq!(escaped("Straße"), "Stra%C3%9Fe");
        assert_eq!(escaped("a&b=c"), "a%26b%3Dc");
        assert_eq!(escaped("St-Étienne_1.0~x"), "St-%C3%89tienne_1.0~x");
        assert_eq!(escaped("The Baker's Dozen"), "The%20Baker%27s%20Dozen");
        assert_eq!(escaped("Café"), "Caf%C3%A9");
        assert_eq!(escaped("1/2?"), "1%2F2%3F");
        assert_eq!(escaped(""), "");
    }
}
