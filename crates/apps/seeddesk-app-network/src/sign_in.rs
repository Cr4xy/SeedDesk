//! RFC 8628 OAuth device-flow client over the bounded HTTP client; secrets and refresh-token
//! rotation go through `TokenStore` (`KeyringTokens` or an unlocked encrypted fallback). Network
//! and browser calls must run off the drawing thread.

use std::time::{Duration, Instant};

use crate::http;
use crate::wait::{ready, Flag, Interest};

const TOKEN_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TOKEN_ANSWER: u64 = 256 * 1024;
const DEFAULT_INTERVAL: u64 = 5;
const MINIMUM_INTERVAL: u64 = 1;
const DEFAULT_EXPIRY: u64 = 900;

#[derive(Clone, PartialEq, Eq)]
pub struct Provider {
    pub device: String,
    pub token: String,
    pub scope: String,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Provider")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Cancelled,
    TimedOut,
    Denied(String),
    /// The kept sign-in is no longer accepted and has to be done again.
    Expired(String),
    Unreachable(String),
    Protocol(String),
}

impl Failure {
    #[must_use]
    pub fn sentence_for(&self, provider: &str) -> String {
        match self {
            Self::Cancelled => "Signing in was cancelled.".to_owned(),
            Self::TimedOut => {
                "The code ran out before signing in was finished. Try again.".to_owned()
            }
            Self::Denied(said) if said.is_empty() => {
                format!("{provider} did not allow the sign-in.")
            }
            Self::Denied(said) => format!("{provider} did not allow the sign-in. It said: {said}"),
            Self::Expired(_) => format!("{provider} no longer accepts this account's saved sign-in. Sign in with {provider} again."),
            Self::Unreachable(detail) => {
                format!("{provider}'s sign-in could not be reached ({detail}).")
            }
            Self::Protocol(detail) => {
                format!("{provider} answered something this app cannot read ({detail}).")
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct DeviceCode {
    pub user_code: String,
    /// What the client polls with; never shown.
    pub device_code: String,
    pub verification_uri: String,
    pub expires_in: Duration,
    pub interval: Duration,
}

impl std::fmt::Debug for DeviceCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "DeviceCode({})", self.user_code)
    }
}

pub fn start_device(provider: &Provider, client_id: &str) -> Result<DeviceCode, Failure> {
    let (status, text) = post(
        &provider.device,
        &[("client_id", client_id), ("scope", provider.scope.as_str())],
    )?;
    read_device_answer(status, &text)
}

fn read_device_answer(status: u16, text: &str) -> Result<DeviceCode, Failure> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| {
        Failure::Protocol(format!("an answer with status {status} that is not JSON"))
    })?;
    if !(200..300).contains(&status) {
        return Err(refusal(&value));
    }
    let field = |name: &str| {
        value
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .filter(|text| !text.is_empty())
    };
    let seconds = |name: &str, default: u64| {
        value
            .get(name)
            .and_then(|seconds| seconds.as_u64().or_else(|| seconds.as_str()?.parse().ok()))
            .unwrap_or(default)
    };
    let verification_uri = field("verification_uri")
        .filter(|uri| secure_endpoint(uri))
        .ok_or_else(|| Failure::Protocol("an answer with no page to sign in on".to_owned()))?;
    Ok(DeviceCode {
        user_code: field("user_code")
            .ok_or_else(|| Failure::Protocol("an answer with no code".to_owned()))?,
        device_code: field("device_code")
            .ok_or_else(|| Failure::Protocol("an answer with no device code".to_owned()))?,
        verification_uri,
        expires_in: Duration::from_secs(seconds("expires_in", DEFAULT_EXPIRY)),
        interval: Duration::from_secs(seconds("interval", DEFAULT_INTERVAL).max(MINIMUM_INTERVAL)),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    Pending,
    SlowDown,
    Done(Tokens),
    Failed(Failure),
}

#[must_use]
pub fn poll_device(provider: &Provider, client_id: &str, device_code: &str) -> Poll {
    let answer = post(
        &provider.token,
        &[
            ("client_id", client_id),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", device_code),
        ],
    );
    let (status, text) = match answer {
        Ok(answer) => answer,
        Err(failure) => return Poll::Failed(failure),
    };
    if (200..300).contains(&status) {
        return match read_token_answer(status, &text) {
            Ok(tokens) => Poll::Done(tokens),
            Err(failure) => Poll::Failed(failure),
        };
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Poll::Failed(Failure::Protocol(format!(
            "an answer with status {status} that is not JSON"
        )));
    };
    match value.get("error").and_then(serde_json::Value::as_str) {
        Some("authorization_pending") => Poll::Pending,
        Some("slow_down") => Poll::SlowDown,
        Some("expired_token" | "code_expired") => Poll::Failed(Failure::TimedOut),
        _ => Poll::Failed(match refusal(&value) {
            Failure::Expired(said) => Failure::Denied(said),
            other => other,
        }),
    }
}

/// Polls at the provider's interval (backing off on `SlowDown`) since polling sooner is refused;
/// `stop` wakes cancellation immediately, returning `Cancelled`, `TimedOut`, or provider errors.
pub fn wait_for_device(
    provider: &Provider,
    client_id: &str,
    code: &DeviceCode,
    stop: &Flag,
) -> Result<Tokens, Failure> {
    poll_paced(
        provider,
        client_id,
        code,
        |interval| {
            let next = Instant::now() + interval;
            // A stop that cannot be waited on is a sign-in that cannot be
            // closed, so it ends here rather than polling unpaced.
            !ready(stop, Interest::Readable, &|| {
                next.checked_duration_since(Instant::now())
            })
            .unwrap_or(true)
        },
        Instant::now,
    )
}

fn poll_paced(
    provider: &Provider,
    client_id: &str,
    code: &DeviceCode,
    pace: impl FnMut(Duration) -> bool,
    clock: impl Fn() -> Instant,
) -> Result<Tokens, Failure> {
    poll_decisions(code, pace, clock, || {
        poll_device(provider, client_id, &code.device_code)
    })
}

fn poll_decisions(
    code: &DeviceCode,
    mut pace: impl FnMut(Duration) -> bool,
    clock: impl Fn() -> Instant,
    mut poll: impl FnMut() -> Poll,
) -> Result<Tokens, Failure> {
    let until = clock()
        .checked_add(code.expires_in)
        .ok_or_else(|| Failure::Protocol("a code expiry that is too long".to_owned()))?;
    let mut interval = code.interval.max(Duration::from_secs(MINIMUM_INTERVAL));
    loop {
        let Some(remaining) = until
            .checked_duration_since(clock())
            .filter(|left| !left.is_zero())
        else {
            return Err(Failure::TimedOut);
        };
        if !pace(interval.min(remaining)) {
            return Err(Failure::Cancelled);
        }
        if clock() >= until {
            return Err(Failure::TimedOut);
        }
        match poll() {
            Poll::Pending => {}
            Poll::SlowDown => interval = interval.saturating_add(Duration::from_secs(5)),
            Poll::Done(tokens) => return Ok(tokens),
            Poll::Failed(failure) => return Err(failure),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access: String,
    /// A new refresh token, when the provider rotated it.
    pub refresh: Option<String>,
    pub expires_in: u64,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Tokens(expires in {}s)", self.expires_in)
    }
}

pub fn refresh(
    provider: &Provider,
    client_id: &str,
    refresh_token: &str,
) -> Result<Tokens, Failure> {
    let (status, text) = post(
        &provider.token,
        &[
            ("client_id", client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("scope", provider.scope.as_str()),
        ],
    )?;
    read_token_answer(status, &text)
}

/// One form post, answering its status and body. A refusal's body says why,
/// so it is read rather than thrown away.
fn post(url: &str, form: &[(&str, &str)]) -> Result<(u16, String), Failure> {
    // Only loopback may use plain HTTP, for local providers and test fixtures.
    let local = url.parse::<ureq::http::Uri>().ok().is_some_and(|uri| {
        uri.scheme_str() == Some("http") && matches!(uri.host(), Some("127.0.0.1" | "[::1]"))
    });
    if !secure_endpoint(url) && !local {
        return Err(Failure::Protocol(
            "a sign-in address that is not secure".to_owned(),
        ));
    }
    let client = http::Client::builder("SeedDesk sign-in")
        .redirects(0)
        .patience(TOKEN_TIMEOUT)
        .limit(MAX_TOKEN_ANSWER)
        .build();
    let response = client.post(url).form(form).send().map_err(failure)?;
    let status = response.status();
    let text = response.text().map_err(failure)?;
    Ok((status, text))
}

/// Whether `endpoint` is an HTTPS address with no fragment and no user
/// information, the only kind a provider's sign-in page or endpoint may have.
fn secure_endpoint(endpoint: &str) -> bool {
    if endpoint.contains('#') {
        return false;
    }
    let Ok(uri) = endpoint.parse::<ureq::http::Uri>() else {
        return false;
    };
    uri.scheme_str() == Some("https")
        && uri
            .authority()
            .is_some_and(|authority| !authority.as_str().contains('@'))
}

fn failure(failure: http::Failure) -> Failure {
    match failure {
        http::Failure::TimedOut => Failure::Unreachable("it stopped answering".to_owned()),
        http::Failure::Unreachable(detail) => Failure::Unreachable(detail),
        http::Failure::Refused(status) => {
            Failure::Protocol(format!("an answer with status {status}"))
        }
        http::Failure::TooLarge(_) => Failure::Protocol("an answer too large to read".to_owned()),
        http::Failure::Unreadable(_) => Failure::Protocol("an answer that is not text".to_owned()),
    }
}

fn read_token_answer(status: u16, text: &str) -> Result<Tokens, Failure> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| {
        Failure::Protocol(format!("an answer with status {status} that is not JSON"))
    })?;
    if !(200..300).contains(&status) {
        return Err(refusal(&value));
    }
    let field = |name: &str| {
        value
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let access = field("access_token")
        .filter(|token| !token.is_empty())
        .ok_or_else(|| Failure::Protocol("an answer with no access token".to_owned()))?;
    Ok(Tokens {
        access,
        refresh: field("refresh_token").filter(|token| !token.is_empty()),
        expires_in: value
            .get("expires_in")
            .and_then(|seconds| seconds.as_u64().or_else(|| seconds.as_str()?.parse().ok()))
            .unwrap_or(3600),
    })
}

fn refusal(value: &serde_json::Value) -> Failure {
    let field = |name: &str| {
        value
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let error = field("error").unwrap_or_default();
    // Microsoft's descriptions carry trace and correlation lines after the
    // sentence a person can use.
    let said = field("error_description")
        .map(|text| {
            let first = text.split("\r\n").next().unwrap_or(&text).to_owned();
            crate::markup::collapse(&first)
        })
        .unwrap_or_else(|| error.clone());
    match error.as_str() {
        "invalid_grant" | "interaction_required" | "consent_required" => Failure::Expired(said),
        _ => Failure::Denied(said),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Kept {
    refresh_token: String,
}

#[must_use]
pub fn kept_secret(refresh_token: &str) -> String {
    serde_json::to_string(&Kept {
        refresh_token: refresh_token.to_owned(),
    })
    .unwrap_or_default()
}

#[must_use]
pub fn refresh_token_of(secret: &str) -> Option<String> {
    serde_json::from_str::<Kept>(secret)
        .ok()
        .map(|kept| kept.refresh_token)
        .filter(|token| !token.is_empty())
}

/// Storage failures are reported separately from provider refusals. A refreshed
/// token is never returned as safely kept when its rotation could not be saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoredFailure {
    SignIn(Failure),
    Storage(crate::keyring::Failure),
}

/// Refresh-token persistence. The keyring is the default implementation; this
/// seam also lets an app keep its explicitly chosen encrypted-file fallback.
pub trait TokenStore {
    fn load(&mut self) -> crate::keyring::Result<String>;
    fn keep(&mut self, refresh_token: &str) -> crate::keyring::Result<()>;
    fn forget(&mut self) -> crate::keyring::Result<()>;
}

pub struct KeyringTokens<'a> {
    pub keyring: &'a mut crate::keyring::Keyring,
    pub identity: crate::keyring::SecretId,
    pub label: String,
    pub metadata: Vec<(String, String)>,
}

impl TokenStore for KeyringTokens<'_> {
    fn load(&mut self) -> crate::keyring::Result<String> {
        let secret = self.keyring.read_text(&self.identity)?;
        refresh_token_of(&secret).ok_or(crate::keyring::Failure::Refused)
    }
    fn keep(&mut self, refresh_token: &str) -> crate::keyring::Result<()> {
        if refresh_token.is_empty() {
            return Err(crate::keyring::Failure::Refused);
        }
        self.keyring.store_text(
            &self.identity,
            &self.label,
            &self.metadata,
            &kept_secret(refresh_token),
        )
    }
    fn forget(&mut self) -> crate::keyring::Result<()> {
        self.keyring.remove(&self.identity)
    }
}

/// Persist a lasting sign-in after the app has validated any service access it
/// requires. An access token without a refresh token cannot become a saved login.
pub fn keep_tokens(store: &mut impl TokenStore, tokens: &Tokens) -> Result<(), StoredFailure> {
    let refresh = tokens
        .refresh
        .as_deref()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            StoredFailure::SignIn(Failure::Protocol(
                "an answer with no lasting sign-in".to_owned(),
            ))
        })?;
    store.keep(refresh).map_err(StoredFailure::Storage)
}

/// Refresh a saved sign-in and persist a rotated refresh token before the caller
/// uses the new access token. An omitted refresh token retains the old one.
pub fn refresh_kept(
    provider: &Provider,
    client_id: &str,
    store: &mut impl TokenStore,
) -> Result<Tokens, StoredFailure> {
    let old = store.load().map_err(StoredFailure::Storage)?;
    let tokens = refresh(provider, client_id, &old).map_err(StoredFailure::SignIn)?;
    keep_rotation(store, &old, &tokens)?;
    Ok(tokens)
}

fn keep_rotation(
    store: &mut impl TokenStore,
    old: &str,
    tokens: &Tokens,
) -> Result<(), StoredFailure> {
    if let Some(renewed) = tokens.refresh.as_deref().filter(|token| *token != old) {
        store.keep(renewed).map_err(StoredFailure::Storage)?;
    }
    Ok(())
}

impl DeviceCode {
    /// Open the provider's page in the person's ordinary browser. The activation
    /// token, when available, comes from the press that began signing in.
    pub fn open_page(&self, activation_token: Option<&str>) -> Result<(), String> {
        crate::open_file::open_resource(
            std::ffi::OsStr::new(&self.verification_uri),
            activation_token,
        )
    }
}

/// A token endpoint of a test's own, answering over plain HTTP on the
/// loopback interface exactly the way Microsoft's answers over HTTPS.
#[cfg(any(test, feature = "test-support"))]
pub mod fake {
    use crate::http::loopback::{Reply, Server};

    use super::Provider;

    pub struct TokenEndpoint {
        server: Server,
    }

    impl TokenEndpoint {
        pub fn start(answers: Vec<(u16, String)>) -> Self {
            Self {
                server: Server::start(
                    answers
                        .into_iter()
                        .map(|(status, body)| Reply::json(status, &body))
                        .collect(),
                ),
            }
        }

        pub fn provider(&self) -> Provider {
            Provider {
                device: self.server.url("/devicecode"),
                token: self.server.url("/token"),
                scope: "imap offline_access".to_owned(),
            }
        }

        pub fn requests(&self) -> Vec<Vec<(String, String)>> {
            self.server
                .asked()
                .iter()
                .map(|asked| asked.form())
                .collect()
        }
    }

    pub fn device_code(user_code: &str) -> (u16, String) {
        (
            200,
            format!(
                "{{\"user_code\":\"{user_code}\",\"device_code\":\"device-1\",\"verification_uri\":\"https://www.microsoft.com/link\",\"expires_in\":900,\"interval\":1,\"message\":\"x\"}}"
            ),
        )
    }

    pub fn pending() -> (u16, String) {
        (
            400,
            "{\"error\":\"authorization_pending\",\"error_description\":\"AADSTS70016: pending\"}"
                .to_owned(),
        )
    }

    pub fn tokens(access: &str, refresh: Option<&str>) -> (u16, String) {
        let refresh = refresh.map_or(String::new(), |token| {
            format!(",\"refresh_token\":\"{token}\"")
        });
        (
            200,
            format!("{{\"token_type\":\"Bearer\",\"expires_in\":3599,\"access_token\":\"{access}\"{refresh}}}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{device_code, pending, tokens, TokenEndpoint};
    use super::{
        kept_secret, poll_paced, read_device_answer, read_token_answer, refresh, refresh_token_of,
        secure_endpoint, start_device, wait_for_device, Failure, Flag, Provider,
    };
    use std::time::{Duration, Instant};

    fn unpaced(
        provider: &Provider,
        code: &super::DeviceCode,
    ) -> (Result<super::Tokens, Failure>, Vec<Duration>) {
        let mut paced = Vec::new();
        let now = Instant::now();
        let result = poll_paced(
            provider,
            "client",
            code,
            |interval| {
                paced.push(interval);
                true
            },
            || now,
        );
        (result, paced)
    }

    fn field<'a>(asked: &'a [(String, String)], name: &str) -> Option<&'a str> {
        asked
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn a_device_sign_in_waits_for_the_page_and_receives_tokens() {
        let endpoint = TokenEndpoint::start(vec![
            device_code("ABCD-EFGH"),
            pending(),
            pending(),
            tokens("access-1", Some("refresh-1")),
        ]);
        let provider = endpoint.provider();
        let code = start_device(&provider, "client").unwrap();
        assert_eq!(code.user_code, "ABCD-EFGH");
        assert_eq!(code.verification_uri, "https://www.microsoft.com/link");
        assert!(
            !format!("{code:?}").contains("device-1"),
            "the device code is never shown"
        );
        let (got, paced) = unpaced(&provider, &code);
        let got = got.unwrap();
        assert_eq!(
            paced,
            [Duration::from_secs(1); 3],
            "every poll waits the interval Microsoft named first"
        );
        assert_eq!(got.access, "access-1");
        assert_eq!(got.refresh.as_deref(), Some("refresh-1"));
        let asked = endpoint.requests();
        assert_eq!(asked.len(), 4);
        assert_eq!(field(&asked[0], "client_id"), Some("client"));
        assert!(field(&asked[0], "scope").is_some());
        assert_eq!(
            field(&asked[3], "grant_type"),
            Some("urn:ietf:params:oauth:grant-type:device_code")
        );
        assert_eq!(field(&asked[3], "device_code"), Some("device-1"));
        assert!(!format!("{got:?}").contains("access-1"));
    }

    #[test]
    fn a_device_sign_in_stops_when_asked_to() {
        let endpoint = TokenEndpoint::start(vec![device_code("ABCD"), pending()]);
        let provider = endpoint.provider();
        let code = start_device(&provider, "client").unwrap();
        let stop = Flag::new().unwrap();
        stop.raise();
        assert_eq!(
            wait_for_device(&provider, "client", &code, &stop),
            Err(Failure::Cancelled)
        );
        assert_eq!(
            endpoint.requests().len(),
            1,
            "a stopped sign-in asks nothing more"
        );
    }

    #[test]
    fn a_declined_or_expired_code_is_said_as_such() {
        let endpoint = TokenEndpoint::start(vec![
            device_code("ABCD"),
            (400, "{\"error\":\"authorization_declined\",\"error_description\":\"The user declined.\"}".to_owned()),
        ]);
        let provider = endpoint.provider();
        let code = start_device(&provider, "client").unwrap();
        assert_eq!(
            unpaced(&provider, &code).0,
            Err(Failure::Denied("The user declined.".to_owned()))
        );
        let endpoint = TokenEndpoint::start(vec![
            device_code("ABCD"),
            (400, "{\"error\":\"expired_token\"}".to_owned()),
        ]);
        let provider = endpoint.provider();
        let code = start_device(&provider, "client").unwrap();
        assert_eq!(unpaced(&provider, &code).0, Err(Failure::TimedOut));
    }

    #[test]
    fn a_device_answer_is_read_carefully() {
        assert!(matches!(
            read_device_answer(200, "no"),
            Err(Failure::Protocol(_))
        ));
        assert!(matches!(
            read_device_answer(200, "{\"user_code\":\"A\",\"device_code\":\"B\",\"verification_uri\":\"http://plain.example\"}"),
            Err(Failure::Protocol(_))
        ));
        let code = read_device_answer(
            200,
            "{\"user_code\":\"A\",\"device_code\":\"B\",\"verification_uri\":\"https://login.microsoft.com/device\",\"interval\":0}",
        )
        .unwrap();
        assert_eq!(
            code.interval,
            Duration::from_secs(1),
            "never polled faster than a second"
        );
        assert_eq!(code.expires_in, Duration::from_secs(900));
        assert!(matches!(
            read_device_answer(400, "{\"error\":\"unauthorized_client\",\"error_description\":\"AADSTS70002: no.\"}"),
            Err(Failure::Denied(said)) if said.contains("AADSTS70002")
        ));
    }

    #[test]
    fn only_plain_https_addresses_count_as_secure() {
        assert!(secure_endpoint("https://login.microsoft.com/device"));
        for bad in [
            "http://example.test",
            "https://user@example.test",
            "https://",
            "https://example.test/#fragment",
            "not an address",
        ] {
            assert!(!secure_endpoint(bad), "{bad}");
        }
    }

    #[test]
    fn a_refused_refresh_says_the_sign_in_must_be_done_again() {
        let endpoint = TokenEndpoint::start(vec![(
            400,
            "{\"error\":\"invalid_grant\",\"error_description\":\"AADSTS70000: The grant is expired.\\r\\nTrace ID: x\"}".to_owned(),
        )]);
        assert_eq!(
            refresh(&endpoint.provider(), "client", "old"),
            Err(Failure::Expired(
                "AADSTS70000: The grant is expired.".to_owned()
            ))
        );
        assert!(Failure::Expired(String::new())
            .sentence_for("Microsoft")
            .contains("Sign in with Microsoft again"));
    }

    #[test]
    fn token_answers_are_read_carefully() {
        assert!(matches!(
            read_token_answer(200, "not json"),
            Err(Failure::Protocol(_))
        ));
        assert!(matches!(
            read_token_answer(200, "{\"expires_in\":5}"),
            Err(Failure::Protocol(_))
        ));
        let rotated =
            read_token_answer(200, "{\"access_token\":\"a\",\"expires_in\":\"60\"}").unwrap();
        assert_eq!(rotated.refresh, None);
        assert_eq!(rotated.expires_in, 60);
    }

    #[test]
    fn the_kept_secret_round_trips() {
        let secret = kept_secret("r-token");
        assert_eq!(refresh_token_of(&secret).as_deref(), Some("r-token"));
        assert_eq!(refresh_token_of("a plain password"), None);
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    #[derive(Default)]
    struct Memory {
        value: String,
        writes: usize,
        refuse: bool,
    }
    impl TokenStore for Memory {
        fn load(&mut self) -> crate::keyring::Result<String> {
            Ok(self.value.clone())
        }
        fn keep(&mut self, token: &str) -> crate::keyring::Result<()> {
            if self.refuse {
                return Err(crate::keyring::Failure::Locked);
            }
            self.value = token.to_owned();
            self.writes += 1;
            Ok(())
        }
        fn forget(&mut self) -> crate::keyring::Result<()> {
            self.value.clear();
            Ok(())
        }
    }
    #[test]
    fn refresh_rotation_is_saved_and_an_omitted_token_preserves_the_old_one() {
        let mut store = Memory {
            value: "old".to_owned(),
            ..Memory::default()
        };
        let mut tokens = Tokens {
            access: "access".to_owned(),
            refresh: None,
            expires_in: 60,
        };
        keep_rotation(&mut store, "old", &tokens).unwrap();
        assert_eq!(store.value, "old");
        assert_eq!(store.writes, 0);
        tokens.refresh = Some("old".to_owned());
        keep_rotation(&mut store, "old", &tokens).unwrap();
        assert_eq!(store.writes, 0);
        tokens.refresh = Some("new".to_owned());
        keep_rotation(&mut store, "old", &tokens).unwrap();
        assert_eq!(store.value, "new");
        assert_eq!(store.writes, 1);
        store.refuse = true;
        assert_eq!(
            keep_rotation(&mut store, "old", &tokens),
            Err(StoredFailure::Storage(crate::keyring::Failure::Locked))
        );
    }
    #[test]
    fn saving_requires_a_lasting_sign_in_and_debug_never_shows_tokens() {
        let mut store = Memory::default();
        let mut tokens = Tokens {
            access: "secret-access".to_owned(),
            refresh: None,
            expires_in: 60,
        };
        assert!(keep_tokens(&mut store, &tokens).is_err());
        assert_eq!(store.writes, 0);
        tokens.refresh = Some("secret-refresh".to_owned());
        keep_tokens(&mut store, &tokens).unwrap();
        assert_eq!(store.value, "secret-refresh");
        assert!(!format!("{tokens:?}").contains("secret"));
        store.forget().unwrap();
        assert!(store.value.is_empty());
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::*;
    #[test]
    fn slowing_down_and_expiry_are_driven_by_the_manual_clock() {
        let base = Instant::now();
        let now = std::cell::Cell::new(base);
        let code = DeviceCode {
            user_code: "A".to_owned(),
            device_code: "hidden".to_owned(),
            verification_uri: "https://example.test".to_owned(),
            expires_in: Duration::from_secs(10),
            interval: Duration::from_secs(1),
        };
        let mut intervals = Vec::new();
        let mut polls = 0;
        let result = poll_decisions(
            &code,
            |interval| {
                intervals.push(interval);
                now.set(now.get() + interval);
                true
            },
            || now.get(),
            || {
                polls += 1;
                if polls == 1 {
                    Poll::SlowDown
                } else {
                    Poll::Pending
                }
            },
        );
        assert_eq!(result, Err(Failure::TimedOut));
        assert_eq!(
            intervals,
            [
                Duration::from_secs(1),
                Duration::from_secs(6),
                Duration::from_secs(3)
            ]
        );
        assert_eq!(polls, 2, "expiry prevents another network request");
        assert_eq!(
            poll_decisions(&code, |_| false, || base, || panic!("cancelled")),
            Err(Failure::Cancelled)
        );
    }
}
