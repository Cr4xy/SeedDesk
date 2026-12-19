//! Display-manager origin comes from immutable PAM/logind service facts.
//! The account may change Type/TTY/Display and supply desktop environment to
//! other PAM stacks; none of those alone proves a display-manager login.
use super::{login::Facts, policy, sys, wire};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub const SERVICES: &str = "/etc/seeddesk/display-manager-pam-services";

pub fn require_account_mode(mode: super::launch_mode::LaunchMode) -> io::Result<()> {
    if mode != super::launch_mode::LaunchMode::Account {
        return Err(wire::invalid(super::launch_mode::MISSING_RECORD_GUIDANCE));
    }
    Ok(())
}

/// Read only root's fixed enrollment record, never open the checkout it names.
/// The account receives this text and resolves its own checkout after adoption.
pub fn checkout(account: &policy::Account) -> io::Result<String> {
    read_checkout(account.uid).map_err(|error| missing_checkout(error, account.uid))
}
fn missing_checkout(error: io::Error, uid: u32) -> io::Error {
    if error.kind() != io::ErrorKind::NotFound {
        return error;
    }
    wire::invalid(&format!(
        "SeedDesk has no checkout recorded for this account in /var/lib/seeddesk/accounts/{uid}. Run sudo make run-fast from your SeedDesk checkout to record it."
    ))
}
fn read_checkout(uid: u32) -> io::Result<String> {
    let directory = Path::new("/var/lib/seeddesk/accounts");
    for parent in [
        Path::new("/var"),
        Path::new("/var/lib"),
        Path::new("/var/lib/seeddesk"),
        directory,
    ] {
        if !policy::protected(parent)?.is_dir() {
            return Err(wire::invalid("unsafe fixed checkout record directory"));
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC | 0o4000)
        .open(directory.join(uid.to_string()))?;
    if !protected_file(&file.metadata()?, 0) {
        return Err(wire::invalid("unsafe fixed checkout record"));
    }
    let mut body = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut body)?;
    checkout_text(&body).map(str::to_owned)
}
fn checkout_text(body: &str) -> io::Result<&str> {
    let path = body
        .strip_suffix('\n')
        .ok_or_else(|| wire::invalid("invalid fixed checkout record"))?;
    if body.len() > MAX_BYTES as usize
        || !path.starts_with('/')
        || path.contains(['\n', '\r', '\0'])
    {
        return Err(wire::invalid("invalid fixed checkout record"));
    }
    Ok(path)
}

/// Login admission continues even when background jobs cannot start.
pub fn start_background() {
    super::background::start_best_effort();
}
const BUILT_IN: &[&str] = &[
    "lightdm",
    "lightdm-autologin",
    "gdm",
    "gdm-password",
    "gdm-autologin",
    "sddm",
    "sddm-autologin",
    "greetd",
    "ly",
    "ly-autologin",
];
// GDM opens the PAM session when its worker is asked to Open, passing only
// XDG_SESSION_TYPE; it sends XDG_SESSION_DESKTOP later, when it starts the
// session program, so pam_systemd never sees it and logind's Desktop stays
// empty for every GDM login (gdm 46 and 50 daemon/gdm-session.c
// gdm_session_open_session and gdm_session_start_session). logind has no
// method to set Desktop afterwards. Only these built-in services may leave it
// unreported; a reported Desktop must still be SeedDesk.
// https://gitlab.gnome.org/GNOME/gdm/-/blob/50.3/daemon/gdm-session.c
const DESKTOP_UNREPORTED: &[&str] = &["gdm", "gdm-password", "gdm-autologin"];
const MAX_BYTES: u64 = 4096;
const MAX_SERVICES: usize = 64;

fn valid_service(service: &str) -> bool {
    !service.is_empty()
        && service.len() <= 64
        && service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !matches!(
            service,
            "su" | "su-l"
                | "sudo"
                | "sudo-i"
                | "run0"
                | "login"
                | "sshd"
                | "runuser"
                | "runuser-l"
                | "systemd-user"
                | "systemd-run"
                | "polkit-1"
                | "lightdm-greeter"
                | "gdm-launch-environment"
                | "sddm-greeter"
                | "other"
        )
}
fn parse_services(body: &str) -> io::Result<Vec<String>> {
    let mut services = Vec::new();
    if body.len() > MAX_BYTES as usize {
        return Err(wire::invalid(
            "display-manager PAM declaration is too large",
        ));
    }
    for service in body.lines() {
        if !valid_service(service) || services.len() == MAX_SERVICES {
            return Err(wire::invalid(
                "display-manager PAM declaration must contain only exact display-manager service names, one per line",
            ));
        }
        services.push(service.to_owned());
    }
    Ok(services)
}
fn protected_file(metadata: &fs::Metadata, owner: u32) -> bool {
    metadata.is_file()
        && metadata.uid() == owner
        && metadata.mode() & 0o022 == 0
        && metadata.nlink() == 1
        && metadata.len() <= MAX_BYTES
}
fn administrator_services() -> io::Result<Vec<String>> {
    let path = Path::new(SERVICES);
    for parent in [Path::new("/etc"), path.parent().unwrap()] {
        match policy::protected(parent) {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            _ => {
                return Err(wire::invalid(
                    "display-manager PAM declaration requires protected root-owned real parent directories",
                ));
            }
        }
    }
    read_services(path, 0)
}
fn read_services(path: &Path, owner: u32) -> io::Result<Vec<String>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC | 0o4000)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error),
    };
    if !protected_file(&file.metadata()?, owner) {
        return Err(wire::invalid(
            "display-manager PAM declaration must be a bounded, single-link root-owned regular file with no group or other writer",
        ));
    }
    let mut body = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut body)?;
    parse_services(&body)
}
pub fn admit(facts: &Facts, account: u32) -> io::Result<()> {
    admit_with(facts, account, &administrator_services()?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryPredicate {
    Type,
    Desktop,
    Tty,
}
impl EntryPredicate {
    fn name(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Desktop => "desktop",
            Self::Tty => "tty",
        }
    }
}
#[derive(Debug)]
struct EntryRefusal {
    predicate: EntryPredicate,
    detail: String,
}
impl std::fmt::Display for EntryRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "This login was not opened for SeedDesk as a local Wayland desktop. {} Choose SeedDesk when you log in.",
            self.detail
        )
    }
}
impl std::error::Error for EntryRefusal {}
fn entry_refusal(predicate: EntryPredicate, detail: String) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        EntryRefusal { predicate, detail },
    )
}
fn observed(value: &str) -> String {
    let bounded: String = value.chars().take(128).collect();
    format!(
        "{bounded:?}{}",
        if value.chars().count() > 128 {
            " (truncated)"
        } else {
            ""
        }
    )
}
pub fn record_refusal(error: &io::Error) {
    if let Some(refusal) = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<EntryRefusal>())
    {
        // This is the fixed component's stderr journal channel. The event
        // contains only a declared predicate, never observed login content.
        eprintln!(
            "seeddesk-spawner: display_manager_admission_refused reason={}",
            refusal.predicate.name()
        );
    }
}
fn tty_matches_vt(tty: &str, vt: u32) -> bool {
    // LightDM 1.33.1 src/wayland-session.c sets PAM_TTY=/dev/tty/%d;
    // logind retains tty/N. A report upstream would make sense: /dev/tty
    // is a character device, not a directory. Match this text only against
    // logind's independently validated VTNr; never open it as a device path.
    tty.is_empty() || tty == format!("tty{vt}") || tty == format!("tty/{vt}")
}
fn admit_with(facts: &Facts, account: u32, extra: &[String]) -> io::Result<()> {
    facts.validate(account)?;
    if facts.kind != "wayland" {
        return Err(entry_refusal(
            EntryPredicate::Type,
            format!(
                "Logind's Type must be \"wayland\"; it is {}.",
                observed(&facts.kind)
            ),
        ));
    }
    let unreported =
        facts.desktop.is_empty() && DESKTOP_UNREPORTED.contains(&facts.service.as_str());
    if !unreported && !facts.desktop.eq_ignore_ascii_case("SeedDesk") {
        return Err(entry_refusal(
            EntryPredicate::Desktop,
            format!(
                "Logind's Desktop must be \"SeedDesk\"; it is {}.",
                observed(&facts.desktop)
            ),
        ));
    }
    if !tty_matches_vt(&facts.tty, facts.vt) {
        return Err(entry_refusal(
            EntryPredicate::Tty,
            format!(
                "Logind's TTY must be empty, \"tty{}\" or \"tty/{}\" for VTNr {}; it is {}.",
                facts.vt,
                facts.vt,
                facts.vt,
                observed(&facts.tty)
            ),
        ));
    }
    if !valid_service(&facts.service) {
        return Err(wire::invalid(
            "This PAM service is not a display-manager login service.",
        ));
    }
    if !BUILT_IN.contains(&facts.service.as_str()) && !extra.contains(&facts.service) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "SeedDesk cannot adopt the display-manager PAM service {}. An administrator must declare this display manager by adding the exact line {} to {} in a root-owned regular file without group or other write access, then log in again.",
                facts.service, facts.service, SERVICES
            ),
        ));
    }
    Ok(())
}

/// The one-shot display-manager preparer: one connection from a display
/// manager's session program, which this process prepares and starts the
/// login's supervisor for, answering with the checkout and the supervisor's
/// pidfd before it ends. The supervisor and guard outlive it in the login's
/// groups.
pub fn prepare_login() -> io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd};
    if super::sys::euid() != 0 {
        return Err(wire::invalid("the display-manager preparer requires root"));
    }
    // The connection is this instance's standard input.
    let mut stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(0) };
    // login bound: the answer is a few bytes on a stream whose reader waits
    // for it, so it never waits for buffer room; a vanished reader fails at
    // once (EPIPE).
    stream.set_write_timeout(Some(std::time::Duration::from_secs(1)))?;
    let started = (|| {
        let mut account = policy::Account::configured()?;
        let opened = super::login::display_manager_login(&account, &stream)?;
        let checkout = checkout(&account)?;
        let started = super::session::start(
            &mut account,
            &opened.facts,
            &opened.leader,
            &checkout,
            super::session::Route::DisplayManager { seat: opened.seat },
            opened.contract,
        )?;
        start_background();
        Ok::<_, io::Error>((checkout, started))
    })();
    let mut answer = super::wire::Writer::default();
    match started {
        Ok((checkout, started)) => {
            answer.byte(0);
            answer.bytes(checkout.as_bytes());
            super::wire::send(
                &mut stream,
                &answer.0,
                &[started.supervisor.pidfd.as_raw_fd()],
            )
        }
        Err(error) => {
            record_refusal(&error);
            eprintln!("seeddesk-spawner: display-manager login preparation refused: {error}");
            answer.byte(1);
            let message = error.to_string();
            answer.bytes(&message.as_bytes()[..message.len().min(4096)]);
            let _ = super::wire::send(&mut stream, &answer.0, &[]);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[track_caller]
    fn entry_refusal(error: &io::Error) -> &EntryRefusal {
        error
            .get_ref()
            .unwrap()
            .downcast_ref::<EntryRefusal>()
            .unwrap()
    }
    #[test]
    fn only_the_host_account_authority_enables_dm_adoption() {
        use super::super::launch_mode::LaunchMode;
        require_account_mode(LaunchMode::Account).unwrap();
        assert_eq!(
            require_account_mode(LaunchMode::Missing)
                .unwrap_err()
                .to_string(),
            super::super::launch_mode::MISSING_RECORD_GUIDANCE
        );
    }
    #[test]
    fn checkout_record_is_only_bounded_text_never_a_root_path_argument() {
        assert_eq!(
            checkout_text("/home/account/checkout\n").unwrap(),
            "/home/account/checkout"
        );
        for body in [
            "",
            "relative\n",
            "/tmp/checkout",
            "/tmp/checkout\nother\n",
            "/tmp/checkout\0\n",
            "/tmp/checkout\r\n",
        ] {
            assert!(checkout_text(body).is_err());
        }
        assert!(checkout_text(&format!("/{}\n", "x".repeat(4096))).is_err());
    }
    #[test]
    fn a_missing_checkout_record_names_its_path_and_the_setup_command() {
        let missing = missing_checkout(io::Error::from(io::ErrorKind::NotFound), 1000).to_string();
        assert!(missing.contains("/var/lib/seeddesk/accounts/1000"));
        assert!(missing.contains("sudo make run-fast"));
        let damaged = missing_checkout(wire::invalid("unsafe fixed checkout record"), 1000);
        assert_eq!(damaged.to_string(), "unsafe fixed checkout record");
    }
    #[test]
    fn dm_and_autologin_origin_is_fixed_service_not_mutable_desktop_fields() {
        let mut facts = super::super::login::tests::facts();
        for service in BUILT_IN {
            facts.service = (*service).into();
            admit_with(&facts, 1000, &[]).unwrap();
        }
        for service in [
            "su",
            "su-l",
            "sudo",
            "sudo-i",
            "run0",
            "login",
            "sshd",
            "runuser",
            "runuser-l",
            "systemd-user",
            "polkit-1",
            "lightdm-greeter",
            "gdm-launch-environment",
            "sddm-greeter",
            "other",
        ] {
            facts.service = service.into();
            assert!(admit_with(&facts, 1000, &[service.into()]).is_err());
        }
        facts.service = "custom-dm".into();
        let error = admit_with(&facts, 1000, &[]).unwrap_err().to_string();
        assert!(error.contains(SERVICES) && error.contains("exact line custom-dm"));
        admit_with(&facts, 1000, &["custom-dm".into()]).unwrap();
        assert!(admit_with(&facts, 1001, &["custom-dm".into()]).is_err());
        facts.service = "lightdm".into();
        for change in [0, 1, 2, 3, 4, 5, 6, 7] {
            let mut bad = facts.clone();
            match change {
                0 => bad.desktop = "Other".into(),
                1 => bad.kind = "tty".into(),
                2 => bad.tty = "tty1".into(),
                3 => bad.class = "greeter".into(),
                4 => bad.remote = true,
                5 => bad.seat = "seat1".into(),
                6 => bad.state = "closing".into(),
                _ => bad.leader = 1,
            }
            assert!(admit_with(&bad, 1000, &[]).is_err());
        }
    }
    #[test]
    fn only_gdm_may_leave_logind_desktop_unreported() {
        let mut facts = super::super::login::tests::facts();
        facts.desktop.clear();
        for service in DESKTOP_UNREPORTED {
            assert!(BUILT_IN.contains(service));
            facts.service = (*service).into();
            admit_with(&facts, 1000, &[]).unwrap();
            let mut other = facts.clone();
            other.desktop = "GNOME".into();
            assert!(admit_with(&other, 1000, &[]).is_err());
            let mut tty = facts.clone();
            tty.kind = "tty".into();
            assert!(admit_with(&tty, 1000, &[]).is_err());
        }
        for service in BUILT_IN
            .iter()
            .filter(|service| !DESKTOP_UNREPORTED.contains(service))
        {
            facts.service = (*service).into();
            let error = admit_with(&facts, 1000, &[]).unwrap_err();
            assert_eq!(entry_refusal(&error).predicate, EntryPredicate::Desktop);
        }
        facts.service = "custom-dm".into();
        assert!(admit_with(&facts, 1000, &["custom-dm".into()]).is_err());
    }
    #[test]
    fn entry_refusal_names_the_exact_predicate_without_relaxing_admission() {
        for (predicate, name, actual) in [
            (EntryPredicate::Type, "Type", "unspecified"),
            (EntryPredicate::Desktop, "Desktop", "Other"),
            (EntryPredicate::Tty, "TTY", "tty7"),
        ] {
            let mut facts = super::super::login::tests::facts();
            match predicate {
                EntryPredicate::Type => facts.kind = actual.into(),
                EntryPredicate::Desktop => facts.desktop = actual.into(),
                EntryPredicate::Tty => facts.tty = actual.into(),
            }
            let error = admit_with(&facts, 1000, &[]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            let refusal = entry_refusal(&error);
            assert_eq!(refusal.predicate, predicate);
            assert!(refusal.detail.contains(name) && refusal.detail.contains(actual));
            assert_eq!(refusal.predicate.name(), name.to_ascii_lowercase());
        }
        let mut facts = super::super::login::tests::facts();
        facts.desktop = "sEeDdEsK".into();
        facts.tty.clear();
        admit_with(&facts, 1000, &[]).unwrap();
        assert_eq!(observed("a\nb"), "\"a\\nb\"");
        assert!(observed(&"a".repeat(129)).ends_with("(truncated)"));
    }
    #[test]
    fn lightdm_tty_text_must_agree_exactly_with_the_validated_logind_vt() {
        for vt in 1..=63 {
            let mut facts = super::super::login::tests::facts();
            facts.vt = vt;
            for tty in [String::new(), format!("tty{vt}"), format!("tty/{vt}")] {
                facts.tty = tty;
                admit_with(&facts, 1000, &[]).unwrap();
            }
            let other = if vt == 63 { 1 } else { vt + 1 };
            for tty in [
                format!("tty{other}"),
                format!("tty/{other}"),
                format!("tty0{vt}"),
                format!("tty/0{vt}"),
                format!("/dev/tty{vt}"),
                format!("/dev/tty/{vt}"),
                format!("tty/{vt}/"),
                format!("tty/{vt}\n"),
                format!("tty/{vt}\0"),
                format!("tty//{vt}"),
                format!("tty/+{vt}"),
                format!("tty/../{vt}"),
            ] {
                facts.tty = tty;
                let error = admit_with(&facts, 1000, &[]).unwrap_err();
                assert_eq!(entry_refusal(&error).predicate, EntryPredicate::Tty);
            }
        }
        for vt in [0, 64, u32::MAX] {
            let mut facts = super::super::login::tests::facts();
            facts.vt = vt;
            for tty in [String::new(), format!("tty{vt}"), format!("tty/{vt}")] {
                facts.tty = tty;
                assert!(admit_with(&facts, 1000, &[]).is_err());
            }
        }
    }
    #[test]
    fn administrator_declaration_is_exact_bounded_and_cannot_add_login_stacks() {
        assert_eq!(
            parse_services("custom-dm\nCustom_DM\n").unwrap(),
            ["custom-dm", "Custom_DM"]
        );
        for body in [
            "su\n",
            "login\n",
            "../lightdm\n",
            "lightdm extra\n",
            "\n",
            "lightdm\rmalformed\n",
        ] {
            assert!(parse_services(body).is_err());
        }
        assert!(parse_services(&"x".repeat(4097)).is_err());
        assert!(parse_services(&"custom-dm\n".repeat(65)).is_err());
    }
    #[test]
    fn declaration_checks_the_open_inode_and_refuses_links_special_files_and_writers() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("services");
        seeddesk_root_atomic_file::write(&path, b"custom-dm\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let owner = fs::metadata(&path).unwrap().uid();
        assert_eq!(read_services(&path, owner).unwrap(), ["custom-dm"]);
        assert!(read_services(&path, owner.wrapping_add(1)).is_err());
        for mode in [0o664, 0o646] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(read_services(&path, owner).is_err());
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let alias = root.path().join("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(read_services(&path, owner).is_err());
        fs::remove_file(&alias).unwrap();
        symlink(&path, &alias).unwrap();
        assert!(read_services(&alias, owner).is_err());
        assert!(read_services(root.path(), owner).is_err());
    }
}
