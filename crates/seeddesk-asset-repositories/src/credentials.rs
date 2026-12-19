//! The sign-ins of repositories reached over HTTPS:
//! `~/.config/seeddesk/app-repository-credentials.json`.
//!
//! ```json
//! {
//!   "schema": 1,
//!   "repositories": {
//!     "our-apps": {
//!       "url": "https://example.invalid/team/our-apps.git",
//!       "username": "me",
//!       "password": "<token>"
//!     }
//!   }
//! }
//! ```
//!
//! A person may paste an address with a sign-in in it,
//! `https://me:<token>@example.invalid/team/our-apps.git`. An address is
//! written to the repository list, shown on the Settings page, written to the
//! status file and every clone's Git configuration, and handed to Git on its
//! command line, which every account on the machine can read. So the sign-in
//! is taken out of the address when it is added ([`separate`]), kept here,
//! readable only by the person's account ([`crate::private_files`]), and
//! handed to Git by a credential helper of SeedDesk's own: the program that
//! runs Git — the Mutator or the merge manager — started again with
//! [`HELPER_ARGUMENT`] and the repository's name. Git learns of the helper
//! through its environment ([`crate::remote::git_environment`]), never its command line, and
//! receives the sign-in on the helper's standard output.
//!
//! The helper list Git would otherwise use is emptied first, so the person's
//! own helpers neither answer for these repositories nor are asked to `store`
//! the sign-in SeedDesk handed out. Only a repository SeedDesk holds a sign-in
//! for is treated so: any other keeps using the person's own helpers.
//!
//! The helper answers only for the HTTPS address it was saved with — the
//! same protocol, host and port, and user name when Git names one — so a
//! redirect or submodule elsewhere never receives it. A sign-in an earlier
//! SeedDesk kept for an `http://` address is never answered: it would cross
//! the network readable by anyone on the way, and SeedDesk no longer adds
//! such an address ([`crate::remote::check_address`]). It never stores or
//! erases anything: the sign-in changes only when the person adds the
//! repository again.
//!
//! The file is written whole and durably, under the configuration lock, so a
//! sign-in and the list that names its repository change together.

use crate::{
    configuration::{self, ConfigurationError},
    locations::Locations,
    lock::{self, LockPurpose, Wait},
    name::RepositoryName,
    private_files,
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    ffi::OsString,
    fmt, fs,
    io::{self, Read, Write},
    path::Path,
};

pub const CREDENTIALS_SCHEMA: u32 = 1;

/// The largest credential file read: far more than every listed and retiring
/// repository's longest address could need.
pub const MAX_CREDENTIALS_BYTES: u64 = 1024 * 1024;

const MAX_REQUEST_BYTES: u64 = 64 * 1024;

/// The argument that makes the Mutator or the merge manager answer as Git's
/// credential helper instead of starting.
pub const HELPER_ARGUMENT: &str = "--seeddesk-app-repository-credential";

pub const CREDENTIALS_VARIABLE: &str = "SEEDDESK_APP_REPOSITORY_CREDENTIALS";

#[derive(Clone, PartialEq, Eq)]
pub struct Signin {
    pub username: String,
    /// Absent when the address named only a user, which may itself be a
    /// token.
    pub password: Option<String>,
}

impl fmt::Debug for Signin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Signin")
            .field("username", &"<hidden>")
            .field("password", &self.password.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    /// The address without its sign-in, which the helper answers for.
    pub url: String,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

impl fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Credential")
            .field("url", &self.url)
            .field("username", &"<hidden>")
            .field("password", &self.password.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

impl Credential {
    fn new(url: &str, signin: Signin) -> Self {
        Self {
            url: url.to_owned(),
            username: signin.username,
            password: signin.password,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Credentials {
    pub repositories: BTreeMap<RepositoryName, Credential>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    repositories: BTreeMap<RepositoryName, Credential>,
}

#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

#[derive(Debug)]
pub enum CredentialsError {
    Unreadable(io::Error),
    TooLarge,
    Malformed(String),
    NewerSchema(u32),
}

impl fmt::Display for CredentialsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(formatter, "it could not be read ({error})"),
            Self::TooLarge => write!(
                formatter,
                "it is larger than the {MAX_CREDENTIALS_BYTES} bytes SeedDesk reads"
            ),
            // The parser's words could quote a sign-in.
            Self::Malformed(_) => formatter.write_str("it is not valid"),
            Self::NewerSchema(schema) => write!(
                formatter,
                "it was written by a newer SeedDesk (format {schema}, this one reads format {CREDENTIALS_SCHEMA})"
            ),
        }
    }
}

impl std::error::Error for CredentialsError {}

/// Read the credential file at `path`. A missing file keeps no sign-in.
pub fn read_file(path: &Path) -> Result<Credentials, CredentialsError> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Credentials::default()),
        Err(error) => return Err(CredentialsError::Unreadable(error)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CREDENTIALS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(CredentialsError::Unreadable)?;
    if bytes.len() as u64 > MAX_CREDENTIALS_BYTES {
        return Err(CredentialsError::TooLarge);
    }
    let schema: Schema = serde_json::from_slice(&bytes)
        .map_err(|error| CredentialsError::Malformed(error.to_string()))?;
    if schema.schema > CREDENTIALS_SCHEMA {
        return Err(CredentialsError::NewerSchema(schema.schema));
    }
    let document: Document = serde_json::from_slice(&bytes)
        .map_err(|error| CredentialsError::Malformed(error.to_string()))?;
    if document.schema != CREDENTIALS_SCHEMA {
        return Err(CredentialsError::Malformed(format!(
            "format {} is not one SeedDesk wrote",
            document.schema
        )));
    }
    Ok(Credentials {
        repositories: document.repositories,
    })
}

pub fn read(locations: &Locations) -> Result<Credentials, CredentialsError> {
    read_file(&locations.credentials())
}

/// Write `credentials` whole, durably and owner-only. The caller holds the
/// configuration lock.
fn write(locations: &Locations, credentials: &Credentials) -> io::Result<()> {
    let document = Document {
        schema: CREDENTIALS_SCHEMA,
        repositories: credentials.repositories.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&document).expect("credentials are plain data");
    bytes.push(b'\n');
    private_files::private_directory(locations.configuration_directory())?;
    private_files::replace_secret(&locations.credentials(), &bytes)
}

/// Where the authority of an HTTP or HTTPS `url` is: its scheme, and the byte
/// range of everything between `://` and the path. `None` for any other
/// address, which carries no sign-in SeedDesk takes out.
fn http_authority(url: &str) -> Option<(&str, std::ops::Range<usize>)> {
    let (scheme, rest) = url.split_once("://")?;
    if !is_http(scheme) {
        return None;
    }
    let start = scheme.len() + "://".len();
    Some((scheme, start..start + authority_length(rest)))
}

fn is_http(scheme: &str) -> bool {
    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
}

/// Returns the byte length of the authority after "://" (up to '/', '?', '#', or a control char
/// such as newline).
/// Shared by separate and redact so every sign-in check agrees on the same boundary and separate
/// never misses what redact flags.
fn authority_length(rest: &str) -> usize {
    rest.find(|character: char| matches!(character, '/' | '?' | '#') || character.is_control())
        .unwrap_or(rest.len())
}

/// Strips and returns the authority sign-in from an HTTP(S) url; non-HTTP(S) URLs pass unchanged
/// only without a password (e.g. ssh://git@host names a user, not a secret).
/// Refuses non-HTTP(S) URLs with passwords (e.g. ftp://me:secret@host) and sign-ins containing
/// characters Git cannot pass to a helper (such as encoded line breaks).
pub fn separate(url: &str) -> Result<(String, Option<Signin>), String> {
    let (clean, signin) = separate_authority(url)?;
    // Reject if holds_signin still matches clean (e.g. leading space before scheme or nested URL
    // with credentials)
    // so detection and stripping can never disagree and a secret-bearing URL is never treated as
    // clean.
    if holds_signin(&clean) {
        return Err("the address holds a sign-in SeedDesk cannot take out of it".to_owned());
    }
    Ok((clean, signin))
}

fn separate_authority(url: &str) -> Result<(String, Option<Signin>), String> {
    let Some((_, authority)) = http_authority(url) else {
        return Ok((url.to_owned(), None));
    };
    let Some(at) = url[authority.clone()].rfind('@') else {
        return Ok((url.to_owned(), None));
    };
    let userinfo = &url[authority.start..authority.start + at];
    let host = &url[authority.start + at + 1..authority.end];
    if host.is_empty() {
        return Err("the address names no host after its sign-in".to_owned());
    }
    let clean = format!(
        "{}{}",
        &url[..authority.start],
        &url[authority.start + at + 1..]
    );
    if userinfo.is_empty() {
        return Ok((clean, None));
    }
    let (username, password) = match userinfo.split_once(':') {
        Some((username, password)) => (username, Some(password)),
        None => (userinfo, None),
    };
    let decode = |text: &str| {
        let decoded = percent_decoded(text)
            .ok_or_else(|| "the sign-in in the address is not valid text".to_owned())?;
        if decoded.chars().any(|character| character.is_control()) {
            return Err(
                "the sign-in in the address holds a control character Git cannot use".to_owned(),
            );
        }
        Ok(decoded)
    };
    let signin = Signin {
        username: decode(username)?,
        password: password.map(decode).transpose()?,
    };
    // `https://:@host` names nobody: it is taken out and nothing is kept.
    if signin.username.is_empty() && signin.password.as_deref().unwrap_or_default().is_empty() {
        return Ok((clean, None));
    }
    Ok((clean, Some(signin)))
}

/// Whether `text` holds an HTTP or HTTPS address with userinfo in it, even
/// an empty one, or any other `<scheme>://` address with a password in it:
/// what [`separate`] takes out of an address and [`redact`] out of any text.
pub fn holds_signin(text: &str) -> bool {
    matches!(redact(text), Cow::Owned(_))
}

/// Redacts userinfo from HTTP(S) URLs and password-bearing non-HTTP(S) URLs (e.g.
/// ftp://me:secret@host) in text such as Git output shown to a person.
/// Username-only non-HTTP(S) URLs (e.g. ssh://git@host) are preserved because they carry no secret.
pub fn redact(text: &str) -> Cow<'_, str> {
    let mut redacted = String::new();
    let mut rest = text;
    let mut changed = false;
    while let Some(separator) = rest.find("://") {
        let scheme_start = rest[..separator]
            .char_indices()
            .rfind(|(_, character)| !character.is_ascii_alphanumeric())
            .map_or(0, |(index, character)| index + character.len_utf8());
        let after = separator + "://".len();
        let authority_end = after + authority_length(&rest[after..]);
        let scheme = &rest[scheme_start..separator];
        // A text may run on after an address on the same line; the authority
        // then takes in more than the address, which can only hide more.
        let authority = &rest[after..authority_end];
        match authority
            .rfind('@')
            .filter(|&at| is_http(scheme) || authority[..at].contains(':'))
        {
            Some(at) => {
                redacted.push_str(&rest[..after]);
                rest = &rest[after + at + 1..];
                changed = true;
            }
            None => {
                redacted.push_str(&rest[..after]);
                rest = &rest[after..];
            }
        }
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    redacted.push_str(rest);
    Cow::Owned(redacted)
}

/// `text` with `%XX` sequences decoded as Git decodes a sign-in; `None` when
/// the bytes are not UTF-8.
fn percent_decoded(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |offset: usize| {
            bytes
                .get(index + offset)
                .and_then(|byte| (*byte as char).to_digit(16))
        };
        match (bytes[index], hex(1), hex(2)) {
            (b'%', Some(high), Some(low)) => {
                decoded.push((high * 16 + low) as u8);
                index += 3;
            }
            (byte, _, _) => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

#[derive(Debug)]
pub enum KeepError {
    /// The configuration could not be read, so nothing was changed.
    Configuration(ConfigurationError),
    /// The credential file could not be read, so it was not written over.
    Unreadable(CredentialsError),
    Io(io::Error),
}

impl fmt::Display for KeepError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(error) => write!(formatter, "the repository list {error}"),
            Self::Unreadable(error) => write!(formatter, "the saved sign-ins: {error}"),
            Self::Io(error) => write!(
                formatter,
                "the saved sign-ins could not be written: {error}"
            ),
        }
    }
}

impl std::error::Error for KeepError {}

/// Under the configuration lock, which the caller holds: change the
/// credentials through `change` and write them back when it changed them.
pub(crate) fn change_locked<T>(
    locations: &Locations,
    change: impl FnOnce(&mut Credentials) -> T,
) -> Result<T, KeepError> {
    let mut credentials = read(locations).map_err(KeepError::Unreadable)?;
    let before = credentials.clone();
    let answer = change(&mut credentials);
    if credentials != before {
        write(locations, &credentials).map_err(KeepError::Io)?;
    }
    Ok(answer)
}

/// Updates credentials for name at credential-free url on add: replaces existing sign-in if signin
/// is Some.
/// If signin is None, drops any credential stored for a different URL under name, but keeps one
/// matching url (since config omits sign-ins).
pub(crate) fn keep_for_added(
    credentials: &mut Credentials,
    name: &RepositoryName,
    url: &str,
    signin: Option<Signin>,
) {
    match signin {
        Some(signin) => {
            credentials
                .repositories
                .insert(name.clone(), Credential::new(url, signin));
        }
        None => {
            if credentials
                .repositories
                .get(name)
                .is_some_and(|kept| kept.url != url)
            {
                credentials.repositories.remove(name);
            }
        }
    }
}

/// Forget the sign-in of `name` once nothing uses its clone any more, unless
/// the list names it again meanwhile.
pub fn forget_unlisted(locations: &Locations, name: &RepositoryName) -> Result<(), KeepError> {
    let _held = lock::acquire(
        &lock::configuration_lock(locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .map_err(KeepError::Io)?;
    if configuration::read(locations)
        .map_err(KeepError::Configuration)?
        .repository(name)
        .is_some()
    {
        return Ok(());
    }
    change_locked(locations, |credentials| {
        credentials.repositories.remove(name);
    })
}

/// Deletes credentials whose repository is neither listed nor has a clone dir, cleaning up orphans
/// left when adding a repo wrote credentials before a failed config write (so clone retirement
/// never sees them).
/// Leaves files untouched if either configuration or credentials cannot be read.
pub fn forget_orphans(locations: &Locations) -> Result<(), KeepError> {
    let _held = lock::acquire(
        &lock::configuration_lock(locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .map_err(KeepError::Io)?;
    let listed = configuration::read(locations).map_err(KeepError::Configuration)?;
    change_locked(locations, |credentials| {
        credentials.repositories.retain(|name, _| {
            listed.repository(name).is_some()
                || fs::symlink_metadata(locations.clone_directory(name)).is_ok()
        });
    })
}

/// Builds the credential helper command (helper + HELPER_ARGUMENT) and file env for name so
/// git_environment makes it Git's sole helper.
/// Returns None if name has no stored sign-in or credentials are unreadable, preventing SeedDesk
/// secrets from reaching the person's own helpers while letting theirs still answer.
pub(crate) fn helper_command(
    locations: &Locations,
    name: &RepositoryName,
    helper: &Path,
) -> Option<(OsString, std::path::PathBuf)> {
    let file = locations.credentials();
    if !read_file(&file).ok()?.repositories.contains_key(name) {
        return None;
    }
    // A value starting with `!` is a shell command, to which Git appends the
    // operation; a quoted path would be taken for a helper's name instead.
    let mut command = OsString::from("!");
    command.push(shell_quoted(helper.as_os_str().as_encoded_bytes()));
    command.push(format!(" {HELPER_ARGUMENT} {name}"));
    Some((command, file))
}

/// `bytes` as one word for the shell Git runs a helper through.
fn shell_quoted(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Answer as Git's credential helper when `arguments` — the program's own,
/// without its name — begin with [`HELPER_ARGUMENT`]; answers the exit status
/// then, and `None` for any other start, which the program goes on with.
pub fn helper_main(arguments: &[String]) -> Option<i32> {
    if arguments.first().map(String::as_str) != Some(HELPER_ARGUMENT) {
        return None;
    }
    let file = std::env::var_os(CREDENTIALS_VARIABLE).map(std::path::PathBuf::from);
    Some(run_helper(
        &arguments[1..],
        file.as_deref(),
        io::stdin().lock(),
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    ))
}

/// The helper itself: `arguments` are the repository's name and Git's
/// operation, `file` the credential file, `request` what Git wrote. Only `get`
/// answers; `store` and `erase` are read and ignored.
pub fn run_helper(
    arguments: &[String],
    file: Option<&Path>,
    request: impl Read,
    answer: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let mut text = Vec::new();
    let _ = request.take(MAX_REQUEST_BYTES).read_to_end(&mut text);
    let [name, operation] = arguments else {
        let _ = writeln!(
            errors,
            "SeedDesk's credential helper was started without a repository and an operation."
        );
        return 0;
    };
    if operation != "get" {
        return 0;
    }
    let Some(file) = file.filter(|file| file.is_absolute()) else {
        let _ = writeln!(
            errors,
            "SeedDesk's credential helper was not told where the sign-ins are kept."
        );
        return 0;
    };
    let credentials = match read_file(file) {
        Ok(credentials) => credentials,
        Err(error) => {
            let _ = writeln!(
                errors,
                "SeedDesk could not read the sign-ins it keeps for Asset Repositories: {error}."
            );
            return 0;
        }
    };
    let Some(credential) = RepositoryName::parse(name)
        .ok()
        .and_then(|name| credentials.repositories.get(&name))
    else {
        return 0;
    };
    if let Some(reply) = reply(credential, &String::from_utf8_lossy(&text)) {
        let _ = answer.write_all(reply.as_bytes());
        let _ = answer.flush();
    }
    0
}

/// Formats the Git credential helper response (username and password) from credential if its URL is
/// HTTPS
/// and request matches its protocol, host, port, and (when specified) username.
fn reply(credential: &Credential, request: &str) -> Option<String> {
    let (scheme, authority) = http_authority(&credential.url)?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let host = percent_decoded(&credential.url[authority])?;
    let mut protocol = None;
    let mut requested_host = None;
    let mut username = None;
    for line in request.lines() {
        if line.is_empty() {
            break;
        }
        match line.split_once('=') {
            Some(("protocol", value)) => protocol = Some(value),
            Some(("host", value)) => requested_host = Some(value),
            Some(("username", value)) => username = Some(value),
            _ => {}
        }
    }
    if !protocol.is_some_and(|protocol| protocol.eq_ignore_ascii_case(scheme))
        || !requested_host.is_some_and(|requested| requested.eq_ignore_ascii_case(&host))
        || username.is_some_and(|username| username != credential.username)
    {
        return None;
    }
    // Without a saved password, the empty one a person would give by pressing
    // Enter at Git's prompt, which Git cannot show in the background.
    Some(format!(
        "username={}\npassword={}\n",
        credential.username,
        credential.password.as_deref().unwrap_or_default()
    ))
}

#[cfg(test)]
#[path = "credentials_tests.rs"]
mod tests;
