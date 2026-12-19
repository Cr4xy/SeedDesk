//! How SeedDesk's Git reaches an asset repository's remote.
//!
//! Whatever a repository's remote sends is built and run as the person's
//! account, so SeedDesk reaches one only over a transport that keeps it
//! intact: HTTPS, SSH, or a repository on this computer (`file://` or a
//! local path). [`check_address`] refuses every other address when it is
//! added — an unencrypted `http://`, `git://` or `ftp://` one, an unknown
//! scheme, a `<helper>::` form that hands the address to another program —
//! and one that holds a password anywhere but in an HTTPS address, where
//! [`crate::credentials`] takes it out. The guardian applies the same check
//! to a list written before, so a saved address it refuses never reaches a
//! command line.
//!
//! Git itself is held to the same rule on every command that reaches a
//! remote ([`git_environment`]): `GIT_ALLOW_PROTOCOL` allows only `https`,
//! `ssh` and `file`, whatever the person's own Git configuration allows, and
//! `http.followRedirects` is off, so a server can never send Git, with the
//! person's credential helpers, to another repository. A refused redirect
//! fails the command; a [`Trace`] of the HTTP headers Git exchanged then
//! names where the server pointed ([`Trace::redirect`]), so the person can
//! add the repository again at that address.

use crate::{credentials, locations::Locations, name::RepositoryName};
use std::{
    ffi::OsString,
    fmt, fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// The transports Git may use for an asset repository, as `GIT_ALLOW_PROTOCOL`
/// names them.
pub const ALLOWED_PROTOCOLS: &str = "https:ssh:file";

/// The largest curl trace read for a redirect: a trace without data holds
/// only headers, a few hundred bytes for each request.
const MAX_TRACE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `http://`, `git://`, `ftp://` or `ftps://`: what travels can be read
    /// and changed on the way.
    Unencrypted {
        scheme: String,
    },
    Unsupported {
        scheme: String,
    },
    /// `<helper>::<address>`, which Git hands to `git-remote-<helper>`.
    RemoteHelper {
        helper: String,
    },
    /// An address other than HTTPS with a password in it, which Git would
    /// put on a command line.
    Password,
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unencrypted { scheme } => write!(
                formatter,
                "“{scheme}://” addresses are not encrypted, so anyone between this computer and the repository could change the apps SeedDesk builds or read a sign-in. Use the repository's https:// or SSH address."
            ),
            Self::Unsupported { scheme } => write!(
                formatter,
                "SeedDesk reaches a repository only at an https://, ssh://, file:// or user@host:path address, or in a folder on this computer, and “{scheme}://” is none of these."
            ),
            Self::RemoteHelper { helper } => write!(
                formatter,
                "SeedDesk does not hand a repository's address to another program with “{helper}::”. Use the repository's https:// or SSH address."
            ),
            Self::Password => formatter.write_str(
                "This address holds a password, which SeedDesk takes out of an https:// address only. Use the https:// address, or sign in with an SSH key or your own Git credential helper.",
            ),
        }
    }
}

impl std::error::Error for Refusal {}

/// Whether `character` may stand in a URL scheme or a remote helper's name
/// as Git reads one (`is_urlschemechar`): a letter or digit, and after the
/// first character also `+`, `-` or `.`.
fn is_scheme_character(first: bool, character: char) -> bool {
    character.is_ascii_alphanumeric() || (!first && matches!(character, '+' | '-' | '.'))
}

fn scheme_length(url: &str) -> usize {
    url.char_indices()
        .find(|&(index, character)| !is_scheme_character(index == 0, character))
        .map_or(url.len(), |(index, _)| index)
}

/// Whether SeedDesk reaches a repository at `url`, read as Git reads it:
/// `https://`, `ssh://`, `file://`, an scp-like `user@host:path` or a local
/// path, without a password anywhere but in an HTTPS address.
pub fn check_address(url: &str) -> Result<(), Refusal> {
    let length = scheme_length(url);
    let (scheme, rest) = url.split_at(length);
    if rest.starts_with("::") {
        return Err(Refusal::RemoteHelper {
            helper: scheme.to_owned(),
        });
    }
    if length > 0 {
        if let Some(after) = rest.strip_prefix("://") {
            // Git tells its transports apart by the scheme as written:
            // `HTTPS://` names a remote helper of that name.
            return match scheme {
                "https" => Ok(()),
                "ssh" | "file" if userinfo_holds_password(after) => Err(Refusal::Password),
                "ssh" | "file" => Ok(()),
                _ if ["http", "git", "ftp", "ftps"]
                    .iter()
                    .any(|unencrypted| scheme.eq_ignore_ascii_case(unencrypted)) =>
                {
                    Err(Refusal::Unencrypted {
                        scheme: scheme.to_owned(),
                    })
                }
                _ => Err(Refusal::Unsupported {
                    scheme: scheme.to_owned(),
                }),
            };
        }
    }
    // Not a URL: Git reads a local path when there is no colon or a slash
    // comes first (`url_is_local_not_ssh`), and an scp-like SSH address
    // otherwise. `user:secret@host:path` reaches SSH as the host `user`
    // with `secret@host:path` as its path, on the command line.
    let colon = url.find(':');
    let local = match (colon, url.find('/')) {
        (None, _) => true,
        (Some(colon), Some(slash)) => slash < colon,
        (Some(_), None) => false,
    };
    if !local {
        let (host, path) = url.split_once(':').unwrap_or((url, ""));
        if !host.contains('@') && !host.starts_with('[') {
            if let Some(at) = path.find('@') {
                if !path[..at].contains('/') && path[at..].contains(':') {
                    return Err(Refusal::Password);
                }
            }
        }
    }
    Ok(())
}

fn userinfo_holds_password(after: &str) -> bool {
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    after[..end]
        .rfind('@')
        .is_some_and(|at| after[..at].contains(':'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalCredentialHelpers {
    Allow,
    /// Clear `credential.helper` so a background fetch never asks an external
    /// helper (such as `gh auth git-credential` or `git-credential-libsecret`)
    /// to wake a locked keyring daemon and spawn headless system prompts.
    Suppress,
}

/// Sets GIT_ALLOW_PROTOCOL (overriding protocol.*), disables http.followRedirects (prevents
/// credential-leaking redirects), and passes config via GIT_CONFIG_* env, never argv.
/// Uses SeedDesk's helper alone when a sign-in is kept (otherwise user helpers unless Suppress),
/// and optionally traces redacted HTTP headers for Trace::redirect.
pub fn git_environment(
    locations: &Locations,
    helper: Option<(&RepositoryName, &Path)>,
    trace: Option<&Path>,
) -> Vec<(OsString, OsString)> {
    git_environment_with_helpers(locations, helper, trace, ExternalCredentialHelpers::Allow)
}

pub fn git_environment_with_helpers(
    locations: &Locations,
    helper: Option<(&RepositoryName, &Path)>,
    trace: Option<&Path>,
    external_helpers: ExternalCredentialHelpers,
) -> Vec<(OsString, OsString)> {
    let mut settings: Vec<(&str, OsString)> = vec![("http.followRedirects", "false".into())];
    let mut environment: Vec<(OsString, OsString)> =
        vec![("GIT_ALLOW_PROTOCOL".into(), ALLOWED_PROTOCOLS.into())];
    if let Some((command, file)) =
        helper.and_then(|(name, helper)| credentials::helper_command(locations, name, helper))
    {
        // An empty value first clears the helpers the person's own
        // configuration lists.
        settings.push(("credential.helper", OsString::new()));
        settings.push(("credential.helper", command));
        environment.push((credentials::CREDENTIALS_VARIABLE.into(), file.into()));
    } else if external_helpers == ExternalCredentialHelpers::Suppress {
        // An empty credential.helper in GIT_CONFIG_* overrides both generic
        // and URL-scoped credential.<url>.helper entries from the person's
        // Git configuration without touching repositories that have a kept
        // SeedDesk sign-in.
        settings.push(("credential.helper", OsString::new()));
    }
    environment.push(("GIT_CONFIG_COUNT".into(), settings.len().to_string().into()));
    for (index, (key, value)) in settings.into_iter().enumerate() {
        environment.push((format!("GIT_CONFIG_KEY_{index}").into(), key.into()));
        environment.push((format!("GIT_CONFIG_VALUE_{index}").into(), value));
    }
    if let Some(trace) = trace {
        environment.push(("GIT_TRACE_CURL".into(), trace.into()));
        environment.push(("GIT_TRACE_CURL_NO_DATA".into(), "1".into()));
        environment.push(("GIT_TRACE_REDACT".into(), "1".into()));
    }
    environment
}

/// An owner-only file in the temporary directory that Git traces one
/// command's HTTP headers into; removed when dropped.
#[derive(Debug)]
pub struct Trace {
    path: PathBuf,
}

impl Trace {
    pub fn create() -> io::Result<Self> {
        Self::create_in(&std::env::temp_dir())
    }

    pub fn create_in(directory: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // A name an earlier process with this number left behind is passed
        // over: the file is only ever created new.
        loop {
            let path = directory.join(format!(
                "seeddesk-asset-repository-git-{}-{}.trace",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(_) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn redirect(&self, address: &str) -> Option<String> {
        let file = fs::File::open(&self.path).ok()?;
        let mut bytes = Vec::new();
        file.take(MAX_TRACE_BYTES).read_to_end(&mut bytes).ok()?;
        redirect_target(&String::from_utf8_lossy(&bytes), address)
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Extracts the first redirect Location from traced headers, resolves it against address, strips
/// /info/refs and any sign-in, and returns it only if fits_in_a_sentence admits it.
pub fn redirect_target(trace: &str, address: &str) -> Option<String> {
    let mut redirected = false;
    for line in trace.lines() {
        let Some((_, header)) = line.split_once("<= Recv header: ") else {
            continue;
        };
        let header = header.trim();
        if let Some(status) = header.strip_prefix("HTTP/") {
            redirected = status
                .split_whitespace()
                .nth(1)
                .is_some_and(|code| code.len() == 3 && code.starts_with('3'));
            continue;
        }
        let Some((field, value)) = header.split_once(':') else {
            continue;
        };
        if !redirected || !field.trim().eq_ignore_ascii_case("location") {
            continue;
        }
        let location = value.trim();
        if location.is_empty() {
            continue;
        }
        let mut target = absolute(location, address);
        if let Some(request) = target.find("/info/refs") {
            target.truncate(request);
        }
        let redacted = credentials::redact(&target);
        return crate::capabilities::fits_in_a_sentence(&redacted).then(|| redacted.into_owned());
    }
    None
}

fn absolute(location: &str, address: &str) -> String {
    if location.contains("://") {
        return location.to_owned();
    }
    let Some((scheme, rest)) = address.split_once("://") else {
        return location.to_owned();
    };
    if let Some(network) = location.strip_prefix("//") {
        return format!("{scheme}://{network}");
    }
    let authority = rest.find(['/', '?', '#']).map_or(rest, |end| &rest[..end]);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if location.starts_with('/') {
        format!("{scheme}://{host}{location}")
    } else {
        location.to_owned()
    }
}

pub fn redirect_message(target: &str) -> String {
    format!(
        "The repository's server sends SeedDesk on to another address, {target}, and SeedDesk does not follow it there. If the repository has moved, remove it on the Asset Repositories page and add it again at that address."
    )
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
