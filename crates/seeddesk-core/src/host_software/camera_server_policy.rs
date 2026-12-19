//! Default PipeWire server provenance, before graph-provided client identities
//! become evidence. The native socket's PID/birth proof remains independent.
use super::*;

const PIPEWIRE: &str = "/usr/bin/pipewire";

/// Call only on the native transport's authenticated server PID, before trusting
/// ClientInfo or the managed-policy ACK. This grants nothing and changes no host
/// service. The native caller fences the same peer birth again at handoff.
pub fn verify_server_runtime(pid: u32) -> Result<()> {
    let mut stage = GuardStage::Process;
    verify_server_runtime_inner(pid, &mut stage).with_context(|| stage)
}

fn verify_server_runtime_inner(pid: u32, stage: &mut GuardStage) -> Result<()> {
    ensure!(pid > 0, "Camera could not identify its media server");
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let before = fs::read_to_string(proc.join("stat"))?;
    let started = process_started(&before, &fs::read_to_string("/proc/stat")?, unsafe {
        libc::sysconf(libc::_SC_CLK_TCK)
    })?;
    *stage = GuardStage::Executable;
    crate::system_executables::verify_stable_system_executable(
        Path::new(PIPEWIRE),
        "Camera media server",
    )?;
    let installed = fs::metadata(PIPEWIRE)?;
    ensure!(
        same_object(&installed, &fs::metadata(proc.join("exe"))?),
        "Camera needs the installed media server to be restarted"
    );
    *stage = GuardStage::Root;
    let root = proc.join("root");
    ensure!(
        same_object(&fs::metadata("/")?, &fs::metadata(&root)?),
        "Camera cannot verify a media server in another filesystem"
    );
    *stage = GuardStage::Arguments;
    validate_server_arguments(&bounded_read(&proc.join("cmdline"), 8192)?)?;
    *stage = GuardStage::Environment;
    let environment = bounded_read(&proc.join("environ"), 65536)?;
    validate_server_environment(&environment)?;
    // PipeWire conf.c only checks XDG_CONFIG_HOME, not XDG_DATA_HOME/global XDG like WirePlumber.
    let search = validate_environment(&environment)?;
    let config = search
        .first()
        .context("Camera could not inspect the media server configuration home")?
        .with_file_name("pipewire");
    // As for the session manager: a refusal a new login clears waits for the
    // remaining checks, and any other refusal is reported first.
    let mut new_login = NewLoginRefusal::default();
    *stage = GuardStage::SearchHistory;
    new_login.defer(
        *stage,
        no_overrides_with_history(
            &root.join(config.strip_prefix("/")?),
            started,
            SearchRootFamily::ServerUserConfig,
        ),
    )?;
    for path in [
        "etc/pipewire/pipewire.conf",
        "etc/pipewire/pipewire.conf.d",
        "usr/share/pipewire/pipewire.conf.d",
        "usr/local/share/pipewire",
        "usr/local/etc/pipewire",
    ] {
        new_login.defer(*stage, no_overrides(&root.join(path), started))?;
    }
    *stage = GuardStage::Version;
    let version_output = version_probe_for(PIPEWIRE)?;
    let version = supported_server_version(&version_output)?;
    *stage = GuardStage::Configuration;
    let (configuration, changed) = protected_file(&root, "usr/share/pipewire/pipewire.conf", 0)?;
    verify_server_configuration(version, &configuration)?;
    new_login.defer(
        *stage,
        changed_before_start(
            changed,
            started,
            "Camera media server configuration changed after startup; start a new login session",
        ),
    )?;
    // The process view must also resolve the compiled-in module directory to
    // protected system files, rather than a same-name account-owned bind mount.
    *stage = GuardStage::Modules;
    let modules = [
        "usr/lib/x86_64-linux-gnu/pipewire-0.3",
        "usr/lib/pipewire-0.3",
        "usr/lib64/pipewire-0.3",
    ]
    .iter()
    .find(|path| root.join(path).is_dir())
    .context("Camera cannot verify media server modules in its supported library locations")?;
    for name in [
        "libpipewire-module-protocol-native.so",
        "libpipewire-module-access.so",
        "libpipewire-module-client-node.so",
    ] {
        let (_, changed) = protected_file(&root, &format!("{modules}/{name}"), 0)?;
        new_login.defer(
            *stage,
            changed_before_start(
                changed,
                started,
                "Camera media server modules changed after startup; start a new login session",
            ),
        )?;
    }
    *stage = GuardStage::Identity;
    ensure!(
        start_ticks(&before)? == start_ticks(&fs::read_to_string(proc.join("stat"))?)?
            && same_object(&installed, &fs::metadata(proc.join("exe"))?),
        "Camera media server changed during inspection"
    );
    new_login.finish(stage)
}

pub(super) fn validate_server_arguments(bytes: &[u8]) -> Result<()> {
    let args = bytes
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .map(std::str::from_utf8)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(
        args.first().is_some_and(|arg| Path::new(arg)
            .file_name()
            .is_some_and(|name| name == "pipewire")),
        "Camera cannot verify a custom media server launch"
    );
    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        match arg {
            "-c" | "--config" => ensure!(
                iter.next() == Some("pipewire.conf"),
                "Camera needs the standard media server configuration"
            ),
            "--config=pipewire.conf" | "-v" | "--verbose" => (),
            _ => bail!("Camera cannot verify custom media server properties or configuration"),
        }
    }
    Ok(())
}

pub(super) fn validate_server_environment(bytes: &[u8]) -> Result<()> {
    for pair in bytes.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        let pair = std::str::from_utf8(pair)?;
        let (key, _) = pair
            .split_once('=')
            .context("Camera could not inspect the media server environment")?;
        // Logging and the socket directory do not replace code/configuration.
        // The native caller authenticates the exact independently selected socket.
        ensure!(
            !(key.starts_with("PIPEWIRE_")
                && ![
                    "PIPEWIRE_RUNTIME_DIR",
                    "PIPEWIRE_DEBUG",
                    "PIPEWIRE_LOG",
                    "PIPEWIRE_LOG_COLOR",
                    "PIPEWIRE_LOG_TIMESTAMP",
                    "PIPEWIRE_LOG_LINE",
                    "PIPEWIRE_LOG_SYSTEMD"
                ]
                .contains(&key))
                && !key.starts_with("SPA_"),
            "Camera cannot verify custom media server runtime or loader properties"
        );
    }
    Ok(())
}

pub(super) fn supported_server_version(output: &str) -> Result<&str> {
    let compiled = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("Compiled with libpipewire "))
        .context("Camera media server did not report its compiled version")?;
    let linked = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("Linked with libpipewire "))
        .context("Camera media server did not report its runtime library version")?;
    ensure!(
        compiled == linked && ["1.0.5", "1.6.9", "1.6.10", "1.6.11", "1.6.12"].contains(&compiled),
        "Camera cannot verify this media server version"
    );
    Ok(compiled)
}

pub(super) fn verify_server_configuration(version: &str, bytes: &[u8]) -> Result<()> {
    // Reviewed PipeWire defaults (RT prio 88, child session-manager/pulse disabled; Fedora
    // 1.6.10-1.6.12 sets rtprio-server=60) with no config text copied. 1.6.10-1.6.12 keep 1.6.9's
    // access/auth/native-protocol/client-permission invariants and identical daemon template.
    let expected: &[&str] = match version {
        "1.0.5" => &["42ec1cb3033edea1f00c620bb501d15d76c066faaf234a1def43b4f582075122"],
        "1.6.9" => &["23d41c7219d1f5cdfecfe61f6fbe9751c954a032dd07115d85e5b7320dac09e5"],
        "1.6.10" | "1.6.11" | "1.6.12" => &[
            "23d41c7219d1f5cdfecfe61f6fbe9751c954a032dd07115d85e5b7320dac09e5",
            "fdc6e4912fb53d788582f8a1924bd1c5e22a0f804968a6922c6e1455265514ae",
        ],
        _ => bail!("Camera cannot verify this media server configuration version"),
    };
    ensure!(expected.contains(&configuration_digest(bytes)?.as_str()), "Camera cannot verify a customized host media server configuration; existing audio is retained");
    Ok(())
}

/// Ignore only comments and whitespace outside strings. Tokens are length
/// framed, preserving punctuation, quoting, escaping and every property value.
pub(super) fn configuration_digest(bytes: &[u8]) -> Result<String> {
    ensure!(
        !bytes.contains(&0),
        "Camera media server configuration contains a zero byte"
    );
    let mut hash = Sha256::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let begin = i;
        if bytes[i] == b'"' {
            i += 1;
            loop {
                let byte = *bytes
                    .get(i)
                    .context("Camera media server configuration has an incomplete string")?;
                i += 1;
                if byte == b'"' {
                    break;
                }
                if byte == b'\\' {
                    ensure!(
                        i < bytes.len(),
                        "Camera media server configuration has an incomplete escape"
                    );
                    i += 1;
                }
            }
        } else if b"{}[]=,:".contains(&bytes[i]) {
            i += 1;
        } else {
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !b"#{}]=[:,\"".contains(&bytes[i])
            {
                i += 1;
            }
        }
        ensure!(
            i > begin && !bytes[begin..i].contains(&0),
            "Camera media server configuration contains an unsupported token"
        );
        hash.update(((i - begin) as u64).to_le_bytes());
        hash.update(&bytes[begin..i]);
    }
    Ok(super::hex_digest(&hash.finalize()))
}
