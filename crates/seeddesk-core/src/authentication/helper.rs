//! Session-user PAM personality of the exact running broker executable.
use super::{identity, zero_bytes, PrivateBytes};
use crate::desktop_protocol::{
    AuthenticationOutcome as Outcome, CredentialFault as Fault, SessionCredential, SessionPrompt,
    SessionPromptStyle as Style, SessionResponse, MAX_SESSION_PROMPT_BYTES,
    MAX_SESSION_SECRET_BYTES,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    fs,
    io::{Read, Write},
    os::{
        fd::FromRawFd,
        unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream,
        },
    },
    path::Path,
    ptr,
    time::Duration,
};

pub const HELPER_ARGUMENT: &str = "--seeddesk-unlock-helper";
pub const CHECK_ARGUMENT: &str = "--seeddesk-unlock-check";
pub const PAM_SERVICE_PATH: &str = crate::locations::PAM_SERVICE_PATH;
pub const PRIVATE_PAM_SERVICE_PATH: &str = crate::locations::PRIVATE_PAM_SERVICE_PATH;
pub(super) const VENDOR_PAM_SERVICE_PATH: &str = crate::locations::VENDOR_PAM_SERVICE_PATH;
const PRIVATE_PAM_DIRECTORY: &str = crate::locations::PRIVATE_PAM_DIRECTORY;

/// Fixed PAM service per credential: device checks use their own service instead of a line in the
/// password stack so a blocking reader never blocks passphrase entry and admins can audit each
/// separately.
pub const fn service_name(credential: SessionCredential) -> &'static str {
    match credential {
        SessionCredential::Password => "seeddesk-unlock",
        SessionCredential::Fingerprint => "seeddesk-unlock-fingerprint",
        SessionCredential::SecurityKey => "seeddesk-unlock-security-key",
    }
}

/// One credential's service in the same directory as the password's, which
/// is the path every location table names.
fn credential_path(password_path: &str, credential: SessionCredential) -> String {
    match credential {
        SessionCredential::Password => password_path.to_owned(),
        _ => Path::new(password_path)
            .with_file_name(service_name(credential))
            .to_string_lossy()
            .into_owned(),
    }
}
// Embedded repository-shipped PAM defaults compiled into the binary so privileged launches install
// the gate-validated bytes rather than reading whatever a checkout currently holds.
include!(concat!(env!("OUT_DIR"), "/pam_defaults.rs"));
#[cfg(test)]
#[path = "pam_defaults_source.rs"]
mod pam_defaults_source;
#[cfg(test)]
const DEFAULT_SERVICE: &str = DEFAULT_SERVICES[0].1;

fn default_service(profile: &crate::host_profiles::Requirements) -> Result<&'static str> {
    DEFAULT_SERVICES
        .iter()
        .find(|(path, _)| *path == profile.unlock_pam_policy)
        .map(|(_, config)| *config)
        .with_context(|| format!("The {} host profile names an unlock policy that this runtime does not carry ({}); install a consistent SeedDesk build or configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md", profile.id, profile.unlock_pam_policy))
}

const DEFAULT_ORIGIN: &str = "# SeedDesk compiled default: ";

fn recorded_default(profile: &crate::host_profiles::Requirements, config: &str) -> String {
    format!("{DEFAULT_ORIGIN}{}\n{config}", profile.unlock_pam_policy)
}

fn installed_default_origin(root: &Path) -> Option<String> {
    let path = host_path(root, PRIVATE_PAM_SERVICE_PATH).ok()?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes).ok()?;
    let line = std::str::from_utf8(&bytes).ok()?.lines().next()?;
    let origin = line.strip_prefix(DEFAULT_ORIGIN)?;
    DEFAULT_SERVICES
        .iter()
        .any(|(path, _)| *path == origin)
        .then(|| origin.to_owned())
}

fn default_at(root: &Path) -> Result<(crate::host_profiles::Requirements, &'static str)> {
    // The alternate root is a controller-fixture boundary, never an
    // environment override. Production always uses the trusted selector.
    let profile = if root == Path::new("/") {
        crate::host_profiles::current()?
    } else {
        crate::host_profiles::profile_from_file(&host_path(root, "/etc/os-release")?)?
    };
    let config = default_service(&profile)?;
    Ok((profile, config))
}

/// The compiled profile's policy name, for preflight's installation notice.
pub fn default_service_description() -> Result<String> {
    let (profile, _) = default_at(Path::new("/"))?;
    Ok(format!("{} ({})", profile.id, profile.unlock_pam_policy))
}
pub(super) const TIMEOUT: Duration = Duration::from_secs(120);
pub(super) const WIRE_LIMIT: usize = 16384;
/// Kernel socket timeouts wake an individual wait. The named watchdog decides
/// whether its two-minute bound elapsed, on ordinary time outside a test clock.
const PAM_TRANSPORT: crate::clock::Watchdog =
    crate::clock::Watchdog::named("authentication.pam_transport");

fn transport(stream: &UnixStream) -> std::io::Result<crate::unix_socket::Watched<'_>> {
    crate::unix_socket::Watched::new(stream, PAM_TRANSPORT, Some(TIMEOUT), Some(TIMEOUT))
}

pub fn verify_service() -> Result<()> {
    verified_service().map(|_| ())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServiceSource {
    Administrator,
    Vendor,
    Private,
}

impl ServiceSource {
    fn path(self) -> &'static str {
        match self {
            Self::Administrator => PAM_SERVICE_PATH,
            Self::Vendor => VENDOR_PAM_SERVICE_PATH,
            Self::Private => PRIVATE_PAM_SERVICE_PATH,
        }
    }

    fn credential_path(self, credential: SessionCredential) -> String {
        credential_path(self.path(), credential)
    }
}

// Dangling admin/vendor symlinks still shadow lower-priority policies so overrides fail closed.
fn service_source(administrator: &Path, vendor: &Path) -> Result<ServiceSource> {
    if present(administrator)? {
        Ok(ServiceSource::Administrator)
    } else if present(vendor)? {
        Ok(ServiceSource::Vendor)
    } else {
        Ok(ServiceSource::Private)
    }
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("Screen unlocking cannot inspect {}; grant the session user search access to its parent directories while keeping them root-owned and protected from group/other writes; see docs/agents/reference/UNLOCKING.md", path.display()))
        }
    }
}

fn verified_service() -> Result<ServiceSource> {
    verified_credential_service(SessionCredential::Password)
}

fn verified_credential_service(credential: SessionCredential) -> Result<ServiceSource> {
    let source = service_source(
        Path::new(&credential_path(PAM_SERVICE_PATH, credential)),
        Path::new(&credential_path(VENDOR_PAM_SERVICE_PATH, credential)),
    )?;
    let path = source.credential_path(credential);
    let path = Path::new(&path);
    verify_service_directories(path)?;
    verify_service_file(path, 0)?;
    Ok(source)
}

fn verify_service_file(path: &Path, owner: u32) -> Result<()> {
    // Never follow an unexpected link or block on a FIFO while validating.
    let metadata = fs::symlink_metadata(path).with_context(|| {
        format!(
            "Screen unlocking needs {}; see docs/agents/reference/UNLOCKING.md",
            path.display()
        )
    })?;
    if !protected(&metadata, owner)
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > 65536
    {
        bail!("Screen unlocking needs a regular, nonempty root-owned {}, with no group or other write access; see docs/agents/reference/UNLOCKING.md", path.display());
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path).with_context(|| format!("Screen unlocking cannot read {}; grant the session user read access and search access to its parent directories (normally file mode 0644 and directory mode 0755), keeping root ownership and no group/other write access; see docs/agents/reference/UNLOCKING.md", path.display()))?;
    let mut config = Vec::new();
    file.take(65537).read_to_end(&mut config)?;
    if config.len() > 65536 {
        bail!("The unlock PAM service is too large; see docs/agents/reference/UNLOCKING.md");
    }
    if !has_explicit_stacks_bytes(&config) {
        bail!("The unlock PAM service must explicitly configure both auth and account rules; see docs/agents/reference/UNLOCKING.md");
    }
    Ok(())
}

/// Validate the policy a launch will use, without installing anything.
/// Returns whether the private default would be written or updated.
pub fn verify_launch_service() -> Result<bool> {
    verify_launch_service_at(Path::new("/"), 0)
}

/// Alternate roots/owners support deterministic controller fixtures only;
/// production callers always select the real host and its privileged owner.
pub fn verify_launch_service_at(root: &Path, owner: u32) -> Result<bool> {
    verify_launch_service_with_output(root, owner, &mut std::io::stderr().lock())
}

fn verify_launch_service_with_output(
    root: &Path,
    owner: u32,
    output: &mut impl Write,
) -> Result<bool> {
    let source = service_source(
        &host_path(root, PAM_SERVICE_PATH)?,
        &host_path(root, VENDOR_PAM_SERVICE_PATH)?,
    )?;
    if source != ServiceSource::Private {
        let path = host_path(root, source.path())?;
        verify_directories_at(root, &path, owner, false)?;
        verify_service_file(&path, owner)?;
        return Ok(false);
    }
    let (profile, config) = match default_at(root) {
        Ok(default) => default,
        Err(selection) => {
            // Release upgrades can leave existing installed files valid even when the new host
            // identity has no profile; selection is only needed to install a new default, so an
            // installed policy validates on its own.
            verify_installed_service_at(root, owner).with_context(|| {
                format!("No host default can be selected ({selection:#}), and the installed unlock policy is unusable")
            })?;
            // Controller callers lack a tracing subscriber; write to stderr and ignore write
            // errors.
            let _ = writeln!(output, "SeedDesk warning: no compiled unlock default matches this host ({selection:#}). Keeping the validated installed private policy at {PRIVATE_PAM_SERVICE_PATH} (compiled default: {}). It will be refreshed when a host profile matches again; configure /etc/pam.d/seeddesk-unlock for an administrator override; see docs/agents/reference/UNLOCKING.md", installed_default_origin(root).as_deref().unwrap_or("unknown to this build"));
            return Ok(false);
        }
    };
    verify_private_includes(root, config).with_context(|| format!("SeedDesk's {} private unlock policy ({}) cannot use this host's PAM stacks; configure /etc/pam.d/seeddesk-unlock for this deployment; see docs/agents/reference/UNLOCKING.md", profile.id, profile.unlock_pam_policy))?;
    let destination = host_path(root, PRIVATE_PAM_SERVICE_PATH)?;
    verify_directories_at(root, &destination, owner, true)?;
    if present(&destination)? {
        let metadata = fs::symlink_metadata(&destination)?;
        if !protected(&metadata, owner) || !metadata.is_file() || metadata.len() > 65536 {
            bail!("SeedDesk's private unlock policy must be a protected root-owned regular file; see docs/agents/reference/UNLOCKING.md");
        }
        return Ok(fs::read(&destination)? != recorded_default(&profile, config).as_bytes());
    }
    Ok(true)
}

/// Maintain the private default as part of the controller's install step.
/// Anything at a system service path belongs to the administrator/vendor.
pub fn install_default_service_at(root: &Path, owner: u32) -> Result<bool> {
    if !verify_launch_service_at(root, owner)? {
        return Ok(false);
    }
    let destination = host_path(root, PRIVATE_PAM_SERVICE_PATH)?;
    let parent = destination
        .parent()
        .context("unlock service has no parent")?;
    let mut missing = Vec::new();
    for path in parent.ancestors().take_while(|path| *path != root) {
        if !present(path)? {
            missing.push(path);
        }
    }
    for path in missing.into_iter().rev() {
        fs::create_dir(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    let (profile, config) = default_at(root)?;
    write_private_service(&recorded_default(&profile, config), &destination, owner)
}

fn host_path(root: &Path, absolute: &str) -> Result<std::path::PathBuf> {
    let path = Path::new(absolute);
    if !root.is_absolute()
        || !path.is_absolute()
        || !path.components().all(|part| {
            matches!(
                part,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
    {
        bail!("Invalid unlock policy path; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md");
    }
    Ok(root.join(path.strip_prefix("/")?))
}

fn verify_directories_at(root: &Path, path: &Path, owner: u32, allow_missing: bool) -> Result<()> {
    for parent in path
        .ancestors()
        .skip(1)
        .take_while(|parent| parent.starts_with(root))
    {
        if present(parent)? {
            verify_directory(parent, owner)?;
        } else if !allow_missing {
            bail!("Screen unlocking needs {}; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md", parent.display());
        }
        if parent == root {
            break;
        }
    }
    Ok(())
}

/// pam_start_confdir resolves relative includes only in the private directory,
/// even when the including file came from /etc. Refuse that trap before launch.
fn verify_private_includes(root: &Path, config: &str) -> Result<()> {
    verify_private_includes_bytes(root, config.as_bytes())
}

fn verify_private_includes_bytes(root: &Path, config: &[u8]) -> Result<()> {
    type Key = (std::path::PathBuf, Option<String>);
    fn scan(
        root: &Path,
        config: &[u8],
        requested: Option<&str>,
        chain: &mut Vec<Key>,
        visited: &mut std::collections::BTreeSet<Key>,
    ) -> Result<()> {
        let logical = super::policy::assemble(config);
        for rule in super::policy::rules_bytes(&logical).filter(|rule| rule.include) {
            if rule.kind != "@include" && requested.is_some_and(|kind| kind != rule.kind) {
                continue;
            }
            let kind = if rule.kind == "@include" {
                requested
            } else {
                Some(rule.kind)
            };
            let target = Path::new(&rule.target);
            let included = target.display();
            if !target.is_absolute() {
                bail!("The host PAM stacks use a relative include ({included}), which cannot resolve through SeedDesk's private unlock directory. Configure /etc/pam.d/seeddesk-unlock to use the host's normal PAM lookup; see docs/agents/reference/UNLOCKING.md");
            }
            // PAM accepts .. and symlinks in absolute include paths. Resolve
            // first, then fence the scratch root; do not reject valid syntax.
            let path = root.join(target.strip_prefix("/")?);
            let resolved = fs::canonicalize(&path).with_context(|| format!("Screen unlocking cannot resolve {included}; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md"))?;
            if !resolved.starts_with(root) {
                bail!("PAM include escapes the installation root; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md");
            }
            let key = (resolved.clone(), kind.map(str::to_owned));
            if chain.contains(&key) || chain.len() >= 32 {
                bail!("The host PAM stacks have cyclic or excessively nested includes. Configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md");
            }
            if visited.contains(&key) {
                continue;
            }
            let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(&resolved)
                .with_context(|| format!("Screen unlocking cannot read {included}; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md"))?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.len() > 65536 {
                bail!("Screen unlocking needs a bounded regular PAM stack at {included}; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md");
            }
            let mut bytes = Vec::new();
            file.take(65537).read_to_end(&mut bytes)?;
            if bytes.len() > 65536 {
                bail!("The host PAM stack is too large; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md");
            }
            chain.push(key.clone());
            scan(root, &bytes, kind, chain, visited)?;
            chain.pop();
            visited.insert(key);
            if visited.len() > 256 {
                bail!("The host PAM stacks include too many files; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md");
            }
        }
        Ok(())
    }
    scan(
        root,
        config,
        None,
        &mut Vec::new(),
        &mut std::collections::BTreeSet::new(),
    )
}

/// Validate the policy that is actually installed after a failed login refresh.
/// This never assumes that a planned replacement reached disk.
pub fn verify_installed_service_at(root: &Path, owner: u32) -> Result<()> {
    let source = service_source(
        &host_path(root, PAM_SERVICE_PATH)?,
        &host_path(root, VENDOR_PAM_SERVICE_PATH)?,
    )?;
    let path = host_path(root, source.path())?;
    let validation = (|| -> Result<()> {
        verify_directories_at(root, &path, owner, false)?;
        verify_service_file(&path, owner)?;
        if source == ServiceSource::Private {
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(&path)?;
            let mut contents = Vec::new();
            file.take(65537).read_to_end(&mut contents)?;
            // The selected service was bounded above; keep the second read bounded
            // too if an administrator replaces it during validation.
            if contents.len() > 65536 {
                bail!(
                    "The unlock PAM service is too large; see docs/agents/reference/UNLOCKING.md"
                );
            }
            verify_private_includes_bytes(root, &contents)?;
        }
        Ok(())
    })();
    if source == ServiceSource::Private {
        validation.context("The installed private unlock policy is unusable; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md")
    } else {
        validation
    }
}

fn write_private_service(config: &str, destination: &Path, owner: u32) -> Result<bool> {
    if present(destination)? {
        let metadata = fs::symlink_metadata(destination)?;
        if !protected(&metadata, owner) || !metadata.is_file() || metadata.len() > 65536 {
            bail!("SeedDesk's private unlock policy must be a protected root-owned regular file; see docs/agents/reference/UNLOCKING.md");
        }
        if fs::read(destination)? == config.as_bytes() {
            return Ok(false);
        }
    }
    let mut file = seeddesk_atomic_file::Replacing::create(destination)?;
    file.file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    file.write_all(config.as_bytes())?;
    file.file().sync_all()?;
    file.commit()?;
    fs::File::open(
        destination
            .parent()
            .context("the service path names no directory")?,
    )?
    .sync_all()?;
    Ok(true)
}

fn protected(metadata: &fs::Metadata, owner: u32) -> bool {
    metadata.uid() == owner && metadata.mode() & 0o022 == 0 && !metadata.file_type().is_symlink()
}

fn verify_directory(path: &Path, owner: u32) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !protected(&metadata, owner) || !metadata.is_dir() {
        bail!("Screen unlocking needs protected root-owned parent directories; {} is unsafe; see docs/agents/reference/UNLOCKING.md", path.display());
    }
    Ok(())
}

fn verify_service_directories(path: &Path) -> Result<()> {
    for parent in path.ancestors().skip(1) {
        verify_directory(parent, 0)?;
    }
    Ok(())
}

#[cfg(test)]
/// Both rule includes and PAM's whole-file include, at any nesting depth.
fn included_services(config: &str) -> impl Iterator<Item = String> + '_ {
    super::policy::rules(config)
        .filter(|rule| rule.include)
        .map(|rule| rule.target.to_string_lossy().into_owned())
}

#[cfg(test)]
fn has_explicit_stacks(config: &str) -> bool {
    has_explicit_stacks_bytes(config.as_bytes())
}

fn has_explicit_stacks_bytes(config: &[u8]) -> bool {
    let logical = super::policy::assemble(config);
    ["auth", "account"]
        .iter()
        .all(|kind| super::policy::rules_bytes(&logical).any(|rule| rule.kind == *kind))
}

#[derive(Serialize, Deserialize)]
pub(super) enum Message {
    Prompt(SessionPrompt),
    Response {
        serial: u64,
        response: SessionResponse,
    },
    Finished(Outcome),
}

pub(super) fn write_message(stream: &mut impl Write, message: &Message) -> Result<()> {
    let mut bytes = PrivateBytes(serde_json::to_vec(message)?);
    let result = (|| {
        if bytes.len() > WIRE_LIMIT {
            bail!("authentication message exceeds limit");
        }
        stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
        stream.write_all(&bytes)?;
        Ok(())
    })();
    zero_bytes(&mut bytes);
    result
}
fn read_message(stream: &mut impl Read) -> Result<Message> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > WIRE_LIMIT {
        bail!("authentication message exceeds limit");
    }
    let mut bytes = PrivateBytes(vec![0; length]);
    let result = stream
        .read_exact(&mut bytes)
        .map_err(anyhow::Error::from)
        .and_then(|()| serde_json::from_slice(&bytes).map_err(anyhow::Error::from));
    zero_bytes(&mut bytes);
    result
}

// Linux-PAM ABI constants from security/_pam_types.h (avoids build-time PAM dev headers).
const PAM_USER: c_int = 2;
const PAM_TTY: c_int = 3;
const PAM_RUSER: c_int = 8;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
// The results this code distinguishes. Everything else is an unreadable
// machine rather than a refused person.
const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_AUTH_ERR: c_int = 7;
const PAM_CRED_INSUFFICIENT: c_int = 8;
const PAM_USER_UNKNOWN: c_int = 10;
const PAM_MAXTRIES: c_int = 11;
const PAM_NEW_AUTHTOK_REQD: c_int = 12;
const PAM_CONV_ERR: c_int = 19;
/// Refuse an empty authentication token, whatever the stack would otherwise
/// have made of one.
const PAM_DISALLOW_NULL_AUTHTOK: c_int = 1;

#[repr(C)]
struct PamMessage {
    style: c_int,
    text: *const c_char,
}
#[repr(C)]
struct PamResponse {
    response: *mut c_char,
    code: c_int,
}
#[repr(C)]
struct PamConversation {
    callback: unsafe extern "C" fn(
        c_int,
        *const *const PamMessage,
        *mut *mut PamResponse,
        *mut c_void,
    ) -> c_int,
    data: *mut c_void,
}
#[link(name = "libpam.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn pam_start(
        service: *const c_char,
        user: *const c_char,
        conv: *const PamConversation,
        handle: *mut *mut c_void,
    ) -> c_int;
    fn pam_start_confdir(
        service: *const c_char,
        user: *const c_char,
        conv: *const PamConversation,
        confdir: *const c_char,
        handle: *mut *mut c_void,
    ) -> c_int;
    fn pam_authenticate(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_acct_mgmt(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_get_item(handle: *const c_void, item: c_int, value: *mut *const c_void) -> c_int;
    fn pam_set_item(handle: *mut c_void, item: c_int, value: *const c_void) -> c_int;
    fn pam_end(handle: *mut c_void, status: c_int) -> c_int;
}
struct Conversation {
    stream: UnixStream,
    serial: u64,
    failed: bool,
}

// Linux-PAM passes an array of message pointers and expects one calloc-owned
// response array (not an array of pointers). On error we free every partial
// response; on success ownership passes to the PAM module. Never unwind across
// this ABI.
unsafe extern "C" fn converse(
    count: c_int,
    messages: *const *const PamMessage,
    responses: *mut *mut PamResponse,
    data: *mut c_void,
) -> c_int {
    if data.is_null() {
        return PAM_CONV_ERR;
    }
    let conversation = unsafe { &mut *data.cast::<Conversation>() };
    if responses.is_null() {
        conversation.failed = true;
        return PAM_CONV_ERR;
    }
    unsafe {
        *responses = ptr::null_mut();
    }
    if count <= 0 || count > 32 || messages.is_null() {
        conversation.failed = true;
        return PAM_CONV_ERR;
    }
    let array = unsafe { libc::calloc(count as usize, std::mem::size_of::<PamResponse>()) }
        .cast::<PamResponse>();
    if array.is_null() {
        conversation.failed = true;
        return PAM_BUF_ERR;
    }
    let result = (|| -> Result<()> {
        for index in 0..count as usize {
            let message = unsafe { *messages.add(index) };
            if message.is_null() {
                bail!("missing PAM message");
            }
            let message = unsafe { &*message };
            let style = match message.style {
                PAM_PROMPT_ECHO_OFF => Style::Masked,
                PAM_PROMPT_ECHO_ON => Style::Visible,
                PAM_ERROR_MSG => Style::Error,
                PAM_TEXT_INFO => Style::Information,
                _ => bail!("unsupported PAM conversation"),
            };
            if message.text.is_null() {
                bail!("missing PAM prompt");
            }
            let len = unsafe { libc::strnlen(message.text, MAX_SESSION_PROMPT_BYTES + 1) };
            if len > MAX_SESSION_PROMPT_BYTES {
                bail!("PAM prompt exceeds limit");
            }
            let bytes = unsafe { std::slice::from_raw_parts(message.text.cast::<u8>(), len) };
            let text = std::str::from_utf8(bytes)?.to_owned();
            conversation.serial += 1;
            let prompt = SessionPrompt {
                serial: conversation.serial,
                style,
                text,
            };
            if !prompt.valid() {
                bail!("invalid PAM prompt");
            }
            let mut stream = transport(&conversation.stream)?;
            write_message(&mut stream, &Message::Prompt(prompt))?;
            // Acknowledge information too: the desktop can display hardware
            // instructions before the module starts waiting for the device.
            let Message::Response { serial, response } = read_message(&mut stream)? else {
                bail!("expected response");
            };
            if serial != conversation.serial
                || response.as_str().len() > MAX_SESSION_SECRET_BYTES
                || response.as_str().contains('\0')
            {
                bail!("invalid response");
            }
            if matches!(style, Style::Masked | Style::Visible) {
                let pointer =
                    unsafe { libc::calloc(response.as_str().len() + 1, 1) }.cast::<c_char>();
                if pointer.is_null() {
                    bail!("allocate PAM response");
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        response.as_str().as_ptr().cast::<c_char>(),
                        pointer,
                        response.as_str().len(),
                    );
                    (*array.add(index)).response = pointer;
                }
            } else if !response.is_empty() {
                bail!("information takes no response");
            }
        }
        Ok(())
    })();
    if result.is_err() {
        conversation.failed = true;
        for index in 0..count as usize {
            let pointer = unsafe { (*array.add(index)).response };
            if !pointer.is_null() {
                let len = unsafe { libc::strlen(pointer) };
                zero_bytes(unsafe { std::slice::from_raw_parts_mut(pointer.cast(), len) });
                unsafe {
                    libc::free(pointer.cast());
                }
            }
        }
        unsafe {
            libc::free(array.cast());
        }
        PAM_CONV_ERR
    } else {
        unsafe {
            *responses = array;
        }
        PAM_SUCCESS
    }
}

fn same_user(handle: *mut c_void, user: &CStr) -> bool {
    let mut value = ptr::null();
    // PAM_USER may be rewritten by modules; an unlock never switches account.
    unsafe {
        pam_get_item(handle, PAM_USER, &mut value) == PAM_SUCCESS
            && !value.is_null()
            && CStr::from_ptr(value.cast()) == user
    }
}
fn transaction(
    source: ServiceSource,
    service: &CStr,
    user: &CStr,
    tty: &CStr,
    conversation: &mut Conversation,
) -> Outcome {
    let conv = PamConversation {
        callback: converse,
        data: (conversation as *mut Conversation).cast(),
    };
    let mut handle = ptr::null_mut();
    let mut status = unsafe {
        match source {
            ServiceSource::Administrator | ServiceSource::Vendor => {
                pam_start(service.as_ptr(), user.as_ptr(), &conv, &mut handle)
            }
            ServiceSource::Private => pam_start_confdir(
                service.as_ptr(),
                user.as_ptr(),
                &conv,
                concat!(seeddesk_location!(PRIVATE_PAM_DIRECTORY), "\0")
                    .as_ptr()
                    .cast(),
                &mut handle,
            ),
        }
    };
    if status != PAM_SUCCESS {
        return fault(Fault::Unreadable);
    }
    // The seat SeedDesk already owns, and the account already sitting at it:
    // this is an existing local session being reopened, not a remote login,
    // and a stack reading PAM_TTY or PAM_RUSER is told exactly that.
    status = unsafe { pam_set_item(handle, PAM_TTY, tty.as_ptr().cast()) };
    if status == PAM_SUCCESS {
        status = unsafe { pam_set_item(handle, PAM_RUSER, user.as_ptr().cast()) };
    }
    if status == PAM_SUCCESS {
        status = unsafe { pam_authenticate(handle, PAM_DISALLOW_NULL_AUTHTOK) };
    }
    let mut outcome = match status {
        PAM_SUCCESS => Outcome::Accepted,
        // All three are one answer on a screen anybody can photograph: an
        // unknown account is never distinguished from a wrong secret.
        PAM_AUTH_ERR | PAM_CRED_INSUFFICIENT | PAM_USER_UNKNOWN => Outcome::Rejected {
            retry_after_micros: 0,
        },
        PAM_MAXTRIES => fault(Fault::AttemptsExceeded),
        _ => fault(Fault::Unreadable),
    };
    if status == PAM_SUCCESS && !same_user(handle, user) {
        status = PAM_AUTH_ERR;
        outcome = fault(Fault::AccountRefused);
    }
    if status == PAM_SUCCESS && !conversation.failed {
        status = unsafe { pam_acct_mgmt(handle, PAM_DISALLOW_NULL_AUTHTOK) };
        outcome = match status {
            PAM_SUCCESS if same_user(handle, user) => Outcome::Accepted,
            PAM_NEW_AUTHTOK_REQD => fault(Fault::TokenExpired),
            _ => fault(Fault::AccountRefused),
        };
    }
    if conversation.failed {
        outcome = fault(Fault::Unreadable);
        status = PAM_CONV_ERR;
    } else if status == PAM_SUCCESS && outcome != Outcome::Accepted {
        status = PAM_AUTH_ERR;
    }
    let ended = unsafe { pam_end(handle, status) };
    if ended != PAM_SUCCESS {
        outcome = fault(Fault::Unreadable);
    }
    outcome
}
pub(super) const fn fault(fault: Fault) -> Outcome {
    Outcome::Faulted { fault }
}

/// Accepts only broker-supplied identity arguments and an inherited socket.
/// This executable is installed mode 0700, never setuid. No CLI configuration
/// override exists, including in fault builds.
pub fn helper_main(arguments: &[std::ffi::OsString]) -> i32 {
    helper_main_using(arguments, super::credentials::enter)
}

// Native PAM tests inject only the credential handoff: their namespace maps
// one UID and cannot become another one. Production always uses `enter` above;
// the installed-password VM witness exercises that actual handoff.
pub(super) fn helper_main_using(
    arguments: &[std::ffi::OsString],
    enter: impl FnOnce(&identity::Account) -> Result<()>,
) -> i32 {
    let result = (|| -> Result<()> {
        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0
            || unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } != 0
        {
            bail!("cannot protect helper memory");
        }
        // The credential is the fifth argument; a supervisor that names none
        // is checking the password, as every supervisor once did.
        if !matches!(arguments.len(), 4 | 5) {
            bail!("invalid helper invocation");
        }
        let credential = match arguments.get(4) {
            None => SessionCredential::Password,
            Some(name) => name
                .to_str()
                .and_then(SessionCredential::from_name)
                .context("invalid credential")?,
        };
        let uid = arguments[1]
            .to_str()
            .context("invalid uid")?
            .parse::<u32>()?;
        if uid == 0 {
            bail!("root session forbidden");
        }
        let account = identity::by_uid(uid)?;
        if arguments[2].to_str() != Some(&account.user) {
            bail!("session identity changed");
        }
        enter(&account)?;
        // Report the login session's virtual terminal as PAM_TTY so modules like pam_access,
        // pam_time, and audit logs see the local seat this session runs on.
        let vt = arguments[3]
            .to_str()
            .context("invalid virtual terminal")?
            .parse::<u8>()?;
        if !crate::login_session::valid_vt(vt) {
            bail!("invalid virtual terminal");
        }
        let tty = CString::new(crate::login_session::tty_path(vt))?;
        // FD 0 is the private connected socket installed by the supervisor.
        let stream = unsafe { UnixStream::from_raw_fd(0) };
        stream.peer_addr()?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        let mut conversation = Conversation {
            stream,
            serial: 0,
            failed: false,
        };
        let source = match verified_credential_service(credential) {
            Ok(source) => source,
            // A device this machine was never set up for is not a refusal
            // anybody has to read: the screen goes on taking the password,
            // and only the password's policy problems are worth its words.
            Err(_) if credential.is_device() => {
                return write_message(
                    &mut transport(&conversation.stream)?,
                    &Message::Finished(fault(Fault::Unreadable)),
                );
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied) =>
            {
                return report_policy_refusal(&conversation.stream, &error);
            }
            Err(error) => return Err(error),
        };
        if let Err(error) = verify_credential_policy(source, credential, false, &account) {
            if credential.is_device() {
                return write_message(
                    &mut transport(&conversation.stream)?,
                    &Message::Finished(fault(Fault::Unreadable)),
                );
            }
            return report_policy_refusal(&conversation.stream, &error);
        }
        let user = CString::new(account.user)?;
        let service = CString::new(service_name(credential))?;
        let outcome = transaction(source, &service, &user, &tty, &mut conversation);
        write_message(
            &mut transport(&conversation.stream)?,
            &Message::Finished(outcome),
        )?;
        Ok(())
    })();
    if result.is_ok() {
        0
    } else {
        1
    }
}

fn report_policy_refusal(stream: &UnixStream, error: &anyhow::Error) -> Result<()> {
    // Use the existing bounded informational conversation. The desktop
    // acknowledges errors without asking for input and retains the repair
    // beside its final refusal. No PAM transaction or response is needed.
    let text = format!("{error:#}");
    let mut remaining = text.as_str();
    let mut serial = 0;
    while !remaining.is_empty() {
        let mut end = remaining.len().min(MAX_SESSION_PROMPT_BYTES);
        while !remaining.is_char_boundary(end) {
            end -= 1;
        }
        serial += 1;
        let prompt = SessionPrompt {
            serial,
            style: Style::Error,
            text: remaining[..end].to_owned(),
        };
        if !prompt.valid() {
            bail!("policy refusal exceeds conversation limits");
        }
        let mut transport = transport(stream)?;
        write_message(&mut transport, &Message::Prompt(prompt))?;
        let Message::Response {
            serial: reply,
            response,
        } = read_message(&mut transport)?
        else {
            bail!("expected policy-error acknowledgement");
        };
        if reply != serial || !response.is_empty() {
            bail!("invalid policy-error acknowledgement");
        }
        remaining = &remaining[end..];
    }
    write_message(
        &mut transport(stream)?,
        &Message::Finished(fault(Fault::Unreadable)),
    )
}

fn verify_user_policy(
    source: ServiceSource,
    planned_default: bool,
    account: &identity::Account,
) -> Result<()> {
    verify_user_policy_at(Path::new("/"), source, planned_default, account)
}

fn verify_credential_policy(
    source: ServiceSource,
    credential: SessionCredential,
    planned_default: bool,
    account: &identity::Account,
) -> Result<()> {
    if credential == SessionCredential::Password {
        return verify_user_policy(source, planned_default, account);
    }
    let path = source.credential_path(credential);
    super::policy::verify(
        Path::new(&path),
        (source == ServiceSource::Private).then(|| Path::new(PRIVATE_PAM_DIRECTORY)),
        None,
        account,
    )
}

fn verify_user_policy_at(
    root: &Path,
    source: ServiceSource,
    planned_default: bool,
    account: &identity::Account,
) -> Result<()> {
    let path = host_path(root, source.path())?;
    let private = source == ServiceSource::Private;
    let planned = if planned_default && private {
        Some(default_at(root)?.1)
    } else {
        None
    };
    super::policy::verify(
        &path,
        private.then(|| Path::new(PRIVATE_PAM_DIRECTORY)),
        planned,
        account,
    )
}

/// Controller-only diagnostic entry: no PAM transaction or credential prompt.
/// It enters the same user context as an attempt, so opens honor ACLs and
/// directory search permissions, not just Unix mode bits examined as root.
pub fn check_main(arguments: &[std::ffi::OsString]) -> i32 {
    let result = (|| -> Result<()> {
        if arguments.len() != 3 || arguments[0] != CHECK_ARGUMENT {
            bail!("Invalid unlock-policy check invocation");
        }
        let uid = arguments[1]
            .to_str()
            .context("Invalid session UID")?
            .parse()?;
        let planned_default = match arguments[2].to_str() {
            Some("private-default-update") => true,
            Some("installed") => false,
            _ => bail!("Invalid unlock-policy check mode"),
        };
        let account = identity::by_uid(uid)?;
        super::credentials::enter(&account)?;
        let source = service_source(
            Path::new(PAM_SERVICE_PATH),
            Path::new(VENDOR_PAM_SERVICE_PATH),
        )?;
        // Stat the selected service as the target user so inaccessible existing parent directories
        // fail even if future mode-0755 parents are absent; planned private updates validate the
        // embedded bytes rather than an obsolete file on disk.
        let _ = present(Path::new(source.path()))?;
        if source != ServiceSource::Private || !planned_default {
            verified_service()?;
        }
        verify_user_policy(source, planned_default, &account)
    })();
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error:#}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_credential_has_its_own_service_beside_the_passwords_in_every_directory() {
        for (credential, name) in [
            (SessionCredential::Password, "seeddesk-unlock"),
            (
                SessionCredential::Fingerprint,
                "seeddesk-unlock-fingerprint",
            ),
            (
                SessionCredential::SecurityKey,
                "seeddesk-unlock-security-key",
            ),
        ] {
            assert_eq!(service_name(credential), name);
            for source in [
                ServiceSource::Administrator,
                ServiceSource::Vendor,
                ServiceSource::Private,
            ] {
                let path = source.credential_path(credential);
                assert_eq!(
                    Path::new(&path).parent(),
                    Path::new(source.path()).parent(),
                    "{path} must sit beside the password's service"
                );
                assert!(path.ends_with(&format!("/{name}")));
            }
            assert_eq!(
                SessionCredential::from_name(credential.name()),
                Some(credential)
            );
        }
        assert_eq!(SessionCredential::from_name("seeddesk-unlock"), None);
    }

    #[test]
    fn unknown_release_keeps_every_compiled_default_for_login_and_restart() {
        for (_, config) in DEFAULT_SERVICES {
            let temporary = protected_tempdir();
            let root = temporary.path();
            fixture_identity(root, "ID=unrecognised\nVERSION_ID=99\n");
            let owner = unsafe { libc::geteuid() };
            for include in included_services(config) {
                let path = host_path(root, &include).unwrap();
                create_protected_dir_all(path.parent().unwrap());
                write_protected(
                    path,
                    "auth required pam_unix.so\naccount required pam_unix.so\n",
                )
                .unwrap();
            }
            let installed = host_path(root, PRIVATE_PAM_SERVICE_PATH).unwrap();
            create_protected_dir_all(installed.parent().unwrap());
            write_protected(&installed, config).unwrap();
            verify_installed_service_at(root, owner).unwrap();
            assert!(!verify_launch_service_at(root, owner).unwrap());
            assert!(!install_default_service_at(root, owner).unwrap());
            assert_eq!(fs::read_to_string(&installed).unwrap(), *config);
            fs::set_permissions(&installed, fs::Permissions::from_mode(0o666)).unwrap();
            assert!(verify_launch_service_at(root, owner).is_err());
        }
    }

    #[test]
    fn unknown_release_unlock_check_reads_installed_policy_without_selection() {
        let temporary = protected_tempdir();
        let root = temporary.path();
        fixture_identity(root, "ID=unrecognised\nVERSION_ID=99\n");
        let path = host_path(root, PRIVATE_PAM_SERVICE_PATH).unwrap();
        create_protected_dir_all(path.parent().unwrap());
        write_protected(
            &path,
            "auth required pam_unix.so\naccount required pam_unix.so\n",
        )
        .unwrap();
        let account = identity::Account {
            user: "fixture".into(),
            uid: 1001,
            gid: 1001,
            home: root.join("home"),
        };
        verify_user_policy_at(root, ServiceSource::Private, false, &account).unwrap();
        assert!(verify_user_policy_at(root, ServiceSource::Private, true, &account).is_err());
        write_protected(
            &path,
            "auth required pam_faillock.so\naccount required pam_unix.so\n",
        )
        .unwrap();
        assert!(verify_user_policy_at(root, ServiceSource::Private, false, &account).is_err());
    }

    // Fixtures set their modes explicitly: the policy checks refuse group
    // writable paths, and a person's shell often runs with umask 002, which a
    // plain create would pass on to every directory and file made here.
    fn protected_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o755))
            .tempdir()
            .unwrap()
    }

    fn create_protected_dir_all(path: impl AsRef<Path>) {
        let path = path.as_ref();
        let missing: Vec<_> = path.ancestors().take_while(|path| !path.exists()).collect();
        for path in missing.into_iter().rev() {
            fs::create_dir(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn write_protected(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
        let existed = path.as_ref().exists();
        seeddesk_atomic_file::write(&path, contents)?;
        if !existed {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        }
        Ok(())
    }

    fn fixture_identity(root: &Path, identity: &str) {
        create_protected_dir_all(root.join("etc"));
        write_protected(root.join("etc/os-release"), identity).unwrap();
    }

    #[test]
    fn unmatched_host_warning_is_visible_and_describes_this_builds_knowledge() {
        let root = protected_tempdir();
        fixture_identity(root.path(), "ID=unrecognised\nVERSION_ID=99\n");
        let policy = host_path(root.path(), PRIVATE_PAM_SERVICE_PATH).unwrap();
        create_protected_dir_all(policy.parent().unwrap());
        for origin in [
            None,
            Some("config/pam/unrecognised-policy"),
            Some(DEFAULT_SERVICES[0].0),
        ] {
            let header = origin
                .map(|origin| format!("{DEFAULT_ORIGIN}{origin}\n"))
                .unwrap_or_default();
            let contents =
                format!("{header}auth required pam_unix.so\naccount required pam_unix.so\n");
            write_protected(&policy, &contents).unwrap();
            let mut output = Vec::new();
            assert!(!verify_launch_service_with_output(
                root.path(),
                unsafe { libc::geteuid() },
                &mut output
            )
            .unwrap());
            let warning = String::from_utf8(output).unwrap();
            assert!(warning.starts_with("SeedDesk warning:"), "{warning}");
            assert!(
                warning.contains("Keeping the validated installed private policy"),
                "{warning}"
            );
            assert!(
                warning.contains("configure /etc/pam.d/seeddesk-unlock"),
                "{warning}"
            );
            assert!(
                warning.contains(if origin == Some(DEFAULT_SERVICES[0].0) {
                    DEFAULT_SERVICES[0].0
                } else {
                    "unknown to this build"
                }),
                "{warning}"
            );
            assert!(!warning.contains("not recorded by the installed version"));
            assert_eq!(fs::read_to_string(&policy).unwrap(), contents);
        }
        struct Unwritable;
        impl Write for Unwritable {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(!verify_launch_service_with_output(
            root.path(),
            unsafe { libc::geteuid() },
            &mut Unwritable
        )
        .unwrap());
        fs::remove_file(policy).unwrap();
        assert!(verify_launch_service_with_output(
            root.path(),
            unsafe { libc::geteuid() },
            &mut Vec::new()
        )
        .is_err());
    }

    #[test]
    fn profile_defaults_select_embedded_bytes_and_check_only_their_own_includes() {
        // Every declared profile must name a compiled policy, even on hosts
        // that select a different one. Inject identities; never read the host.
        let document: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/host-requirements.json"))
                .unwrap();
        for profile in document["profiles"].as_array().unwrap() {
            let rule = &profile["releases"][0]["matches"][0];
            let mut identity = std::collections::BTreeMap::new();
            for (field, value) in rule.as_object().unwrap() {
                let key = match field.as_str() {
                    "id" => "ID",
                    "version_id" | "version_id_prefix" => "VERSION_ID",
                    "id_like" => "ID_LIKE",
                    "ubuntu_codename" => "UBUNTU_CODENAME",
                    _ => panic!("unknown fixture identity rule"),
                };
                identity.insert(key.to_owned(), value.as_str().unwrap().to_owned());
            }
            let mut selected = crate::host_profiles::parse_profiles(
                include_str!("../../../../config/host-requirements.json"),
                &identity,
            )
            .unwrap();
            let config = default_service(&selected).unwrap();
            let root = protected_tempdir();
            let owner = unsafe { libc::geteuid() };
            let os_release = identity
                .iter()
                .map(|(key, value)| format!("{key}=\"{value}\"\n"))
                .collect::<String>();
            fixture_identity(root.path(), &os_release);
            let includes = included_services(config).collect::<Vec<_>>();
            if !includes.is_empty() {
                let error = verify_launch_service_at(root.path(), owner).unwrap_err();
                let message = format!("{error:#}");
                assert!(
                    message.contains(&selected.id) && message.contains(&includes[0]),
                    "{message}"
                );
                for include in includes {
                    let path = host_path(root.path(), &include).unwrap();
                    create_protected_dir_all(path.parent().unwrap());
                    write_protected(
                        path,
                        "auth required pam_unix.so\naccount required pam_unix.so\n",
                    )
                    .unwrap();
                }
            }
            assert!(verify_launch_service_at(root.path(), owner).unwrap());
            assert!(!host_path(root.path(), PRIVATE_PAM_SERVICE_PATH)
                .unwrap()
                .exists());
            assert!(install_default_service_at(root.path(), owner).unwrap());
            assert_eq!(
                fs::read_to_string(host_path(root.path(), PRIVATE_PAM_SERVICE_PATH).unwrap())
                    .unwrap(),
                recorded_default(&selected, config)
            );
            assert!(!verify_launch_service_at(root.path(), owner).unwrap());
            verify_installed_service_at(root.path(), owner).unwrap();
            assert_eq!(
                installed_default_origin(root.path()).as_deref(),
                Some(selected.unlock_pam_policy.as_str())
            );
            // An unmatched identity keeps the installed default, including its
            // provenance. A later matching launch refreshes outdated bytes.
            let installed = host_path(root.path(), PRIVATE_PAM_SERVICE_PATH).unwrap();
            let previous = format!(
                "{}# previous compiled revision\n",
                recorded_default(&selected, config)
            );
            write_protected(&installed, &previous).unwrap();
            fixture_identity(root.path(), "ID=unrecognised\nVERSION_ID=99\n");
            assert!(!install_default_service_at(root.path(), owner).unwrap());
            assert_eq!(fs::read_to_string(&installed).unwrap(), previous);
            fixture_identity(root.path(), &os_release);
            assert!(install_default_service_at(root.path(), owner).unwrap());
            assert_eq!(
                fs::read_to_string(&installed).unwrap(),
                recorded_default(&selected, config)
            );
            for unknown in ["", "config/pam/unrecognised-policy"] {
                selected.unlock_pam_policy = unknown.into();
                assert!(default_service(&selected).is_err());
            }
        }
    }

    #[test]
    fn the_helper_transport_keeps_both_two_minute_socket_bounds() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let _transport = transport(&stream).unwrap();
        assert_eq!(TIMEOUT, Duration::from_secs(120));
        assert_eq!(stream.read_timeout().unwrap(), Some(TIMEOUT));
        assert_eq!(stream.write_timeout().unwrap(), Some(TIMEOUT));
    }
    #[test]
    fn incomplete_services_cannot_use_an_implicit_stack() {
        for config in [
            "",
            "# auth and account",
            "auth required pam_deny.so",
            "account required pam_deny.so",
            "@include common-auth",
            "--auth required pam_deny.so\naccount required pam_deny.so",
        ] {
            assert!(!has_explicit_stacks(config));
        }
        assert!(has_explicit_stacks(DEFAULT_SERVICE));
    }
    #[test]
    fn the_default_service_is_installed_only_where_its_own_includes_exist() {
        assert_eq!(
            included_services(DEFAULT_SERVICE).collect::<Vec<_>>(),
            ["/etc/pam.d/common-account"]
        );
        assert_eq!(
            included_services("# auth include common-auth\nauth required pam_deny.so\n").count(),
            0
        );
    }
    #[test]
    fn launch_policy_validation_is_read_only_and_rejects_nested_relative_includes() {
        let directory = protected_tempdir();
        let root = directory.path();
        fixture_identity(root, "ID=ubuntu\nVERSION_ID=24.04\n");
        let owner = unsafe { libc::geteuid() };
        let pam = root.join("etc/pam.d");
        create_protected_dir_all(&pam);
        for name in ["common-auth", "common-account"] {
            write_protected(
                pam.join(name),
                "auth required pam_deny.so\naccount required pam_deny.so\n",
            )
            .unwrap();
        }
        assert!(verify_launch_service_at(root, owner).unwrap());
        assert!(!root.join("var").exists());
        // Follow two absolute edges before the relative edge, including PAM's
        // line continuations. Module arguments named include are not edges.
        write_protected(
            pam.join("common-account"),
            "account include /etc/pam.d/first\n",
        )
        .unwrap();
        write_protected(pam.join("first"), "@include /etc/pam.d/second\n").unwrap();
        for nested in [
            "account include relative",
            "@include relative",
            "account substack relative",
            "-account substack relative",
            "account include \\\n relative",
        ] {
            write_protected(pam.join("second"), nested).unwrap();
            let error = format!("{:#}", verify_launch_service_at(root, owner).unwrap_err());
            assert!(error.contains("relative include"), "{nested}: {error}");
            assert!(
                error.contains("Configure /etc/pam.d/seeddesk-unlock"),
                "{error}"
            );
            assert!(!root.join("var").exists());
            assert!(install_default_service_at(root, owner).is_err());
            assert!(!root.join("var").exists());
        }
        write_protected(
            pam.join("second"),
            "account required pam_deny.so include relative\n",
        )
        .unwrap();
        assert!(verify_launch_service_at(root, owner).unwrap());
        assert!(install_default_service_at(root, owner).unwrap());
        assert!(!verify_launch_service_at(root, owner).unwrap());
    }

    #[test]
    fn private_include_scan_rejects_cycles_and_missing_absolute_stacks() {
        let directory = protected_tempdir();
        let root = directory.path();
        create_protected_dir_all(root.join("etc/pam.d"));
        write_protected(
            root.join("etc/pam.d/loop"),
            "auth substack /etc/pam.d/loop\n",
        )
        .unwrap();
        assert!(verify_private_includes(root, "auth include /etc/pam.d/loop").is_err());
        assert!(verify_private_includes(root, "@include /etc/pam.d/missing").is_err());
        // A system override keeps ordinary lookup semantics and does not
        // require or scan the stacks used only by the private default.
        let override_path = root.join("etc/pam.d/seeddesk-unlock");
        write_protected(
            &override_path,
            "auth include relative\naccount substack relative\n",
        )
        .unwrap();
        fs::set_permissions(&override_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!verify_launch_service_at(root, unsafe { libc::geteuid() }).unwrap());
        assert!(!install_default_service_at(root, unsafe { libc::geteuid() }).unwrap());
        assert!(!root.join("var").exists());
    }

    #[test]
    fn the_private_default_is_current_complete_and_protected() {
        let directory = protected_tempdir();
        let destination = directory.path().join("seeddesk-unlock");
        let owner = unsafe { libc::geteuid() };

        assert!(write_private_service(DEFAULT_SERVICE, &destination, owner).unwrap());
        assert_eq!(fs::read_to_string(&destination).unwrap(), DEFAULT_SERVICE);
        // Whatever umask the invoking account brought to sudo, PAM can read it.
        assert_eq!(fs::metadata(&destination).unwrap().mode() & 0o777, 0o644);
        verify_service_file(&destination, owner).unwrap();
        assert!(!write_private_service(DEFAULT_SERVICE, &destination, owner).unwrap());

        // This private file is SeedDesk's, so an earlier default is replaced
        // atomically on a later launch. Administrator files are never passed here.
        let before = fs::metadata(&destination).unwrap().ino();
        let updated = format!("{DEFAULT_SERVICE}# updated default\n");
        assert!(write_private_service(&updated, &destination, owner).unwrap());
        assert_ne!(fs::metadata(&destination).unwrap().ino(), before);
        assert_eq!(fs::read_to_string(&destination).unwrap(), updated);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn administrator_then_vendor_then_private_even_for_invalid_entries() {
        use std::os::unix::fs::symlink;
        let directory = protected_tempdir();
        let administrator = directory.path().join("administrator");
        let vendor = directory.path().join("vendor");
        let selected = || service_source(&administrator, &vendor).unwrap();
        assert_eq!(selected(), ServiceSource::Private);
        symlink("missing", &vendor).unwrap();
        assert_eq!(selected(), ServiceSource::Vendor);
        create_protected_dir_all(&administrator);
        assert_eq!(selected(), ServiceSource::Administrator);
        fs::remove_dir(&administrator).unwrap();
        symlink("missing", &administrator).unwrap();
        assert_eq!(selected(), ServiceSource::Administrator);
    }

    #[test]
    fn private_policy_validation_refuses_incomplete_unsafe_and_foreign_files() {
        let directory = protected_tempdir();
        let destination = directory.path().join("seeddesk-unlock");
        let owner = unsafe { libc::geteuid() };
        assert!(verify_service_file(&destination, owner).is_err());
        for config in [
            "",
            "auth required pam_permit.so\n",
            "@include common-auth\n",
        ] {
            write_protected(&destination, config).unwrap();
            assert!(verify_service_file(&destination, owner).is_err());
        }
        write_protected(&destination, DEFAULT_SERVICE).unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(verify_service_file(&destination, owner.wrapping_add(1)).is_err());
        for mode in [0o664, 0o646] {
            fs::set_permissions(&destination, fs::Permissions::from_mode(mode)).unwrap();
            assert!(verify_service_file(&destination, owner).is_err());
            assert!(write_private_service(DEFAULT_SERVICE, &destination, owner).is_err());
        }
        fs::remove_file(&destination).unwrap();
        std::os::unix::fs::symlink("missing", &destination).unwrap();
        assert!(verify_service_file(&destination, owner).is_err());
        assert!(write_private_service(DEFAULT_SERVICE, &destination, owner).is_err());
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o775)).unwrap();
        assert!(verify_directory(directory.path(), owner).is_err());
    }
    #[test]
    fn response_debug_and_decoding_never_expose_rejected_input() {
        let response = SessionResponse::copy_of("private-factor").unwrap();
        assert!(!format!("{response:?}").contains("private-factor"));
        for value in [
            "x".repeat(MAX_SESSION_SECRET_BYTES + 1),
            "nul\0factor".to_owned(),
        ] {
            let error =
                serde_json::from_str::<SessionResponse>(&serde_json::to_string(&value).unwrap())
                    .unwrap_err();
            assert!(!error.to_string().contains(&value));
        }
    }
    #[test]
    fn relative_scan_uses_pam_comment_and_continuation_assembly() {
        let tmp = protected_tempdir();
        let root = tmp.path();
        create_protected_dir_all(root.join("etc/pam.d"));
        for config in [
            "auth required pam_x.so # note \\\nauth include relative\n",
            "auth include\\ \t\nrelative\n",
            "auth\\\ninclude relative\n",
        ] {
            write_protected(root.join("etc/pam.d/stack"), config).unwrap();
            let error = verify_private_includes(root, "auth include /etc/pam.d/stack").unwrap_err();
            assert!(
                error.to_string().contains("relative include"),
                "{config:?}: {error:#}"
            );
        }
    }
    #[test]
    fn private_include_scan_filters_types_and_accepts_empty_and_parent_paths() {
        let tmp = protected_tempdir();
        let root = tmp.path();
        create_protected_dir_all(root.join("etc/pam.d/dir"));
        let stack = root.join("etc/pam.d/stack");
        write_protected(
            &stack,
            "auth required pam_deny.so\nsession include relative\n",
        )
        .unwrap();
        verify_private_includes(root, "auth include /etc/pam.d/stack").unwrap();
        write_protected(root.join("etc/pam.d/empty"), b"").unwrap();
        verify_private_includes(root, "auth include /etc/pam.d/dir/../empty").unwrap();
        // The same file included under a second type must be scanned again.
        write_protected(
            &stack,
            "auth required pam_deny.so\naccount include relative\n",
        )
        .unwrap();
        assert!(verify_private_includes(
            root,
            "auth include /etc/pam.d/stack\naccount include /etc/pam.d/stack"
        )
        .is_err());
        // @include inherits the parent's requested type.
        write_protected(&stack, "@include /etc/pam.d/other\n").unwrap();
        write_protected(
            root.join("etc/pam.d/other"),
            "session include relative\nauth required pam_deny.so\n",
        )
        .unwrap();
        verify_private_includes(root, "auth include /etc/pam.d/stack").unwrap();
    }
    #[test]
    fn private_include_scan_accepts_non_utf8_comments_but_still_checks_edges() {
        let tmp = protected_tempdir();
        let root = tmp.path();
        create_protected_dir_all(root.join("etc/pam.d"));
        let stack = root.join("etc/pam.d/stack");
        write_protected(
            &stack,
            b"# Latin-1: caf\xe9\nauth required pam_permit.so # \xff\n",
        )
        .unwrap();
        verify_private_includes(root, "auth include /etc/pam.d/stack").unwrap();
        write_protected(&stack, b"# \xff\nauth include relative\n").unwrap();
        let error = verify_private_includes(root, "auth include /etc/pam.d/stack")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("relative include")
                && error.contains("Configure /etc/pam.d/seeddesk-unlock"),
            "{error}"
        );
    }

    #[test]
    fn byte_include_paths_and_installed_service_use_the_shared_pam_parser() {
        use std::os::unix::ffi::OsStringExt;
        let tmp = protected_tempdir();
        let root = tmp.path();
        fixture_identity(root, "ID=ubuntu\nVERSION_ID=24.04\n");
        let owner = unsafe { libc::geteuid() };
        let pam = root.join("etc/pam.d");
        create_protected_dir_all(&pam);
        let leaf = pam.join(std::ffi::OsString::from_vec(b"caf\xe9".to_vec()));
        write_protected(&leaf, b"# \xff\naccount required pam_permit.so\n").unwrap();
        write_protected(
            pam.join("common-account"),
            b"# \xe9\naccount include /etc/pam.d/caf\xe9\n",
        )
        .unwrap();
        assert!(verify_launch_service_at(root, owner).unwrap());
        assert!(install_default_service_at(root, owner).unwrap());
        verify_installed_service_at(root, owner).unwrap();
        let installed = host_path(root, PRIVATE_PAM_SERVICE_PATH).unwrap();
        let mut bytes = DEFAULT_SERVICE.as_bytes().to_vec();
        bytes.extend_from_slice(b"# caf\xe9\n");
        write_protected(&installed, bytes).unwrap();
        verify_installed_service_at(root, owner).unwrap();
        fs::remove_file(&leaf).unwrap();
        let error = format!(
            "{:#}",
            verify_installed_service_at(root, owner).unwrap_err()
        );
        assert!(
            error.contains("cannot resolve")
                && error.contains("configure /etc/pam.d/seeddesk-unlock"),
            "{error}"
        );
    }
}
