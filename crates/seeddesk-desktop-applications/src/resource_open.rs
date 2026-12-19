//! Helper-side association and activation descriptions, without generation state.
use crate::associations;
use seeddesk_core::{
    base_directories,
    desktop_protocol::{validate_launch_activation_source, LaunchActivationSource},
    resource_choice::{self as wire, Handler},
};
use std::path::{Path, PathBuf};
pub fn association_default(mime_type: &str) -> Result<Option<String>, String> {
    let sources = associations::association_sources()?;
    Ok(associations::associations::Snapshot::of(&sources)
        .resolve(mime_type)
        .effective)
}
pub fn save_default(mime_type: &str, handler: &Handler) -> Result<(), String> {
    associations::save_default(&[mime_type.to_owned()], &handler.association_id())
}

/// MIME types whose handlers execute the file (binaries, installers, desktop entries, scripts,
/// JARs). Sandboxed apps' files of these types must always prompt so a default handler cannot
/// execute sandbox-written code outside the sandbox.
const CODE_TYPES: &[&str] = &[
    "application/x-executable",
    "application/x-pie-executable",
    "application/x-sharedlib",
    "application/x-elf",
    "application/vnd.appimage",
    "application/x-iso9660-appimage",
    // Desktop entries and Windows shortcuts start whatever they name.
    "application/x-desktop",
    "application/x-ms-shortcut",
    // Windows programs and installers, which Wine-style handlers run.
    "application/x-ms-dos-executable",
    "application/x-msdos-program",
    "application/x-msdownload",
    "application/x-dosexec",
    "application/x-ms-ne-executable",
    "application/vnd.microsoft.portable-executable",
    "application/x-msi",
    "application/x-ms-installer",
    "application/x-ole-storage",
    "application/x-bat",
    "application/x-msdos-batch",
    "application/java-archive",
    "application/x-java-archive",
    "application/x-jar",
    "application/x-java-jnlp-file",
    "application/x-shellscript",
    "text/x-shellscript",
    "text/x-sh",
    "application/x-sh",
    "application/x-csh",
    "application/x-zsh",
    "application/x-fishscript",
    "text/x-python",
    "text/x-python3",
    "application/x-python",
    "application/x-python-code",
    "application/x-python-bytecode",
    "application/x-perl",
    "text/x-perl",
    "application/x-ruby",
    "text/x-ruby",
    "application/x-php",
    "text/x-php",
    "application/x-tcl",
    "text/x-tcl",
    "text/x-lua",
    "application/x-awk",
    "application/javascript",
    "text/javascript",
    "application/x-powershell",
    // Software packages, which run their own scripts as they install.
    "application/vnd.debian.binary-package",
    "application/x-deb",
    "application/x-rpm",
    "application/x-redhat-package-manager",
    "application/vnd.flatpak",
    "application/vnd.flatpak.ref",
    "application/vnd.flatpak.repo",
    "application/vnd.snap",
];

pub fn runs_code(mime_type: &str) -> bool {
    let mime_type = mime_type.to_ascii_lowercase();
    CODE_TYPES.contains(&mime_type.as_str())
}

/// Where the Always answers given about one sandboxed application's files
/// stand: its own association file, never read as anybody's default.
fn caller_choices(
    config_home: &Path,
    application: &str,
) -> Result<associations::associations::Source, String> {
    if !wire::valid_id(application) || application.starts_with('.') {
        return Err("The sandboxed application has no identity a choice can be kept for.".into());
    }
    Ok(associations::associations::Source {
        path: config_home
            .join("seeddesk")
            .join("sandboxed-opening")
            .join(format!("{application}.list")),
        scope: associations::associations::Scope::User,
    })
}

fn config_home() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| "This session names no home directory.".to_owned())?;
    Ok(base_directories::Home::Config.below(&home))
}

/// The program a sandboxed application's file of this type opens with
/// without asking, which only the person's own Always for that application
/// and type sets. A type that runs code never has one.
pub fn caller_default(application: &str, mime_type: &str) -> Result<Option<String>, String> {
    caller_default_in(&config_home()?, application, mime_type)
}
pub fn caller_default_in(
    config_home: &Path,
    application: &str,
    mime_type: &str,
) -> Result<Option<String>, String> {
    if runs_code(mime_type) {
        return Ok(None);
    }
    let source = caller_choices(config_home, application)?;
    Ok(associations::associations::Snapshot::of(&[source])
        .resolve(mime_type)
        .effective)
}

/// Keep an Always given in a question a sandboxed application caused, for
/// that application and type only. The shared default is left alone.
pub fn save_caller_default(
    application: &str,
    mime_type: &str,
    handler: &Handler,
) -> Result<(), String> {
    save_caller_default_in(&config_home()?, application, mime_type, handler)
}
pub fn save_caller_default_in(
    config_home: &Path,
    application: &str,
    mime_type: &str,
    handler: &Handler,
) -> Result<(), String> {
    if runs_code(mime_type) {
        return Err("Files like this are always asked about, so the choice was not kept.".into());
    }
    let source = caller_choices(config_home, application)?;
    associations::associations::set_default_in(
        std::slice::from_ref(&source),
        &source.path,
        &[mime_type.to_owned()],
        &handler.association_id(),
    )
}
pub fn valid_activation(token: Option<&str>) -> bool {
    token.is_none_or(|token| token.len() <= 512)
        && validate_launch_activation_source(&match token {
            Some(token) => LaunchActivationSource::DesktopServiceRequestWithToken {
                request: 1,
                token: token.to_owned(),
            },
            None => LaunchActivationSource::DesktopServiceRequest { request: 1 },
        })
        .is_ok()
}
pub fn valid_mime_type(mime_type: &str) -> bool {
    mime_type.len() <= 255
        && mime_type.split_once('/').is_some_and(|(kind, subtype)| {
            !kind.is_empty()
                && !subtype.is_empty()
                && !subtype.contains('/')
                && mime_type
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() && byte != b';')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::resource_choice::ProgramKind;

    fn viewer() -> Handler {
        Handler {
            kind: ProgramKind::Entry,
            program: "org.example.Viewer".into(),
            name: "Viewer".into(),
            detail: String::new(),
            claims: true,
            default: false,
            sandbox: None,
        }
    }

    #[test]
    fn types_that_normally_run_code_are_recognised() {
        for mime_type in [
            "application/x-executable",
            "application/x-pie-executable",
            "application/x-desktop",
            "application/x-shellscript",
            "text/x-python3",
            "application/x-java-archive",
            "application/java-archive",
            "application/x-ms-dos-executable",
            "application/x-msdownload",
            "application/x-msi",
            "APPLICATION/X-MSI",
        ] {
            assert!(runs_code(mime_type), "{mime_type}");
        }
        for mime_type in [
            "text/plain",
            "image/png",
            "application/pdf",
            "inode/directory",
            "x-scheme-handler/https",
        ] {
            assert!(!runs_code(mime_type), "{mime_type}");
        }
    }

    #[test]
    fn an_always_for_a_sandboxed_application_is_kept_for_it_and_that_type_alone() {
        let config = tempfile::tempdir().unwrap();
        let home = config.path();
        assert_eq!(
            caller_default_in(home, "org.example.Sandboxed", "text/plain"),
            Ok(None)
        );
        save_caller_default_in(home, "org.example.Sandboxed", "text/plain", &viewer()).unwrap();
        assert_eq!(
            caller_default_in(home, "org.example.Sandboxed", "text/plain"),
            Ok(Some("org.example.Viewer.desktop".into()))
        );
        assert_eq!(
            caller_default_in(home, "org.example.Sandboxed", "image/png"),
            Ok(None)
        );
        assert_eq!(
            caller_default_in(home, "org.example.Other", "text/plain"),
            Ok(None)
        );
        assert!(!home.join("mimeapps.list").exists());
        assert!(!home.join("seeddesk-mimeapps.list").exists());
    }

    #[test]
    fn a_type_that_runs_code_is_never_remembered_for_a_sandboxed_application() {
        let config = tempfile::tempdir().unwrap();
        let home = config.path();
        assert!(save_caller_default_in(
            home,
            "org.example.Sandboxed",
            "application/x-msi",
            &viewer()
        )
        .is_err());
        // Even a hand-written record does not open one without asking.
        std::fs::create_dir_all(home.join("seeddesk/sandboxed-opening")).unwrap();
        seeddesk_atomic_file::write(
            home.join("seeddesk/sandboxed-opening/org.example.Sandboxed.list"),
            "[Default Applications]\napplication/x-msi=org.example.Viewer.desktop\n",
        )
        .unwrap();
        assert_eq!(
            caller_default_in(home, "org.example.Sandboxed", "application/x-msi"),
            Ok(None)
        );
    }

    #[test]
    fn a_sandbox_identity_cannot_name_another_place() {
        let config = tempfile::tempdir().unwrap();
        for application in ["../escape", "a/b", "", ".hidden"] {
            assert!(caller_default_in(config.path(), application, "text/plain").is_err());
            assert!(
                save_caller_default_in(config.path(), application, "text/plain", &viewer())
                    .is_err()
            );
        }
    }
}
