use super::*;
use crate::configuration;
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    process::{Command, Output, Stdio},
};

const TOKEN: &str = "ghp_secret0123456789";

fn locations() -> (tempfile::TempDir, Locations) {
    let home = tempfile::tempdir().unwrap();
    let locations = Locations::under_home(home.path());
    (home, locations)
}

fn name(text: &str) -> RepositoryName {
    RepositoryName::parse(text).unwrap()
}

fn variables(environment: &[(OsString, OsString)]) -> BTreeMap<String, String> {
    environment
        .iter()
        .map(|(key, value)| {
            (
                key.to_str().unwrap().to_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

#[test]
fn only_https_ssh_and_local_addresses_are_reached() {
    for accepted in [
        "https://example.invalid/team/apps.git",
        "https://me:tok@example.invalid/team/apps.git",
        "ssh://git@example.invalid/team/apps.git",
        "ssh://git@[::1]:22/team/apps.git",
        "git@example.invalid:team/apps.git",
        "git@example.invalid:team/a@b.git",
        "example.invalid:team/apps.git",
        "file:///srv/apps.git",
        "/srv/My Projects/apps.git",
        "/srv/a:b@c:d/apps.git",
        "./apps",
        "apps",
    ] {
        assert_eq!(check_address(accepted), Ok(()), "{accepted}");
    }
    for (refused, expected) in [
        (
            "http://example.invalid/apps.git",
            Refusal::Unencrypted {
                scheme: "http".to_owned(),
            },
        ),
        (
            "HTTP://tok@example.invalid/apps.git",
            Refusal::Unencrypted {
                scheme: "HTTP".to_owned(),
            },
        ),
        (
            "git://example.invalid/apps.git",
            Refusal::Unencrypted {
                scheme: "git".to_owned(),
            },
        ),
        (
            "ftp://me:secret@example.invalid/apps.git",
            Refusal::Unencrypted {
                scheme: "ftp".to_owned(),
            },
        ),
        (
            "ftps://example.invalid/apps.git",
            Refusal::Unencrypted {
                scheme: "ftps".to_owned(),
            },
        ),
        (
            "HTTPS://example.invalid/apps.git",
            Refusal::Unsupported {
                scheme: "HTTPS".to_owned(),
            },
        ),
        (
            "persistent-https://example.invalid/apps.git",
            Refusal::Unsupported {
                scheme: "persistent-https".to_owned(),
            },
        ),
        (
            "git+ssh://example.invalid/apps.git",
            Refusal::Unsupported {
                scheme: "git+ssh".to_owned(),
            },
        ),
        (
            "ext::sh -c touch% /tmp/x",
            Refusal::RemoteHelper {
                helper: "ext".to_owned(),
            },
        ),
        (
            "https::https://example.invalid/apps.git",
            Refusal::RemoteHelper {
                helper: "https".to_owned(),
            },
        ),
        (
            "example.invalid::apps",
            Refusal::RemoteHelper {
                helper: "example.invalid".to_owned(),
            },
        ),
        (
            "ssh://me:secret@example.invalid/apps.git",
            Refusal::Password,
        ),
        ("ssh://:@example.invalid/apps.git", Refusal::Password),
        ("file://me:secret@localhost/srv/apps.git", Refusal::Password),
        ("me:secret@example.invalid:apps.git", Refusal::Password),
    ] {
        assert_eq!(check_address(refused), Err(expected), "{refused}");
        let said = check_address(refused).unwrap_err().to_string();
        assert!(
            said.starts_with(|character: char| character.is_uppercase() || character == '“')
                && said.ends_with('.'),
            "{said}"
        );
        assert!(!said.contains("secret"), "{said}");
    }
}

#[test]
fn an_address_seeddesk_does_not_reach_is_refused_when_it_is_added_and_its_sign_in_never_kept() {
    let (_home, locations) = locations();
    for url in [
        format!("http://me:{TOKEN}@example.invalid/apps.git"),
        format!("ftp://me:{TOKEN}@example.invalid/apps.git"),
        format!("ssh://me:{TOKEN}@example.invalid/apps.git"),
        "git://example.invalid/apps.git".to_owned(),
        "ext::sh -c true".to_owned(),
    ] {
        let refused = configuration::add(&locations, &url, None).unwrap_err();
        assert!(
            matches!(refused, configuration::ChangeError::Address(_)),
            "{url}: {refused:?}"
        );
        assert!(!refused.to_string().contains(TOKEN), "{refused}");
    }
    assert!(!locations.configuration().exists(), "nothing was listed");
    assert!(!locations.credentials().exists(), "no sign-in was kept");
    assert!(configuration::add(&locations, "ssh://git@example.invalid/apps.git", None).is_ok());
}

#[test]
fn every_remote_command_is_held_to_the_allowed_transports_and_follows_no_redirect() {
    let (_home, locations) = locations();
    let apps = name("apps");
    let helper = Path::new("/opt/seeddesk/mutator");
    let plain = variables(&git_environment(&locations, Some((&apps, helper)), None));
    assert_eq!(
        plain,
        BTreeMap::from(
            [
                ("GIT_ALLOW_PROTOCOL", "https:ssh:file"),
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "http.followRedirects"),
                ("GIT_CONFIG_VALUE_0", "false"),
            ]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
        ),
        "without a kept sign-in the person's own helpers answer"
    );

    configuration::add(
        &locations,
        &format!("https://me:{TOKEN}@example.invalid/apps.git"),
        None,
    )
    .unwrap();
    let trace = Path::new("/tmp/trace");
    let kept = variables(&git_environment(
        &locations,
        Some((&apps, helper)),
        Some(trace),
    ));
    assert_eq!(kept["GIT_ALLOW_PROTOCOL"], "https:ssh:file");
    assert_eq!(kept["GIT_CONFIG_COUNT"], "3");
    assert_eq!(kept["GIT_CONFIG_KEY_0"], "http.followRedirects");
    assert_eq!(kept["GIT_CONFIG_VALUE_0"], "false");
    assert_eq!(kept["GIT_CONFIG_KEY_1"], "credential.helper");
    assert_eq!(kept["GIT_CONFIG_VALUE_1"], "");
    assert_eq!(kept["GIT_CONFIG_KEY_2"], "credential.helper");
    assert_eq!(
        kept["GIT_CONFIG_VALUE_2"],
        "!'/opt/seeddesk/mutator' --seeddesk-app-repository-credential apps"
    );
    assert_eq!(
        kept[credentials::CREDENTIALS_VARIABLE],
        locations.credentials().to_str().unwrap()
    );
    assert_eq!(kept["GIT_TRACE_CURL"], "/tmp/trace");
    assert_eq!(kept["GIT_TRACE_CURL_NO_DATA"], "1");
    assert_eq!(kept["GIT_TRACE_REDACT"], "1");
    assert!(kept.values().all(|value| !value.contains(TOKEN)));

    let without_helper = variables(&git_environment(&locations, None, None));
    assert_eq!(without_helper["GIT_CONFIG_COUNT"], "1");
    assert!(!without_helper.contains_key(credentials::CREDENTIALS_VARIABLE));
}

/// Git run as SeedDesk runs it for a remote, under `home` with a global
/// configuration that allows every transport and follows every redirect.
fn git(home: &Path, environment: &[(OsString, OsString)], arguments: &[&str]) -> Output {
    let global = home.join("gitconfig");
    seeddesk_atomic_file::write(
        &global,
        "[protocol]\n\tallow = always\n[http]\n\tfollowRedirects = true\n",
    )
    .unwrap();
    Command::new("git")
        .args(arguments)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &global)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("HOME", home)
        .env("LC_ALL", "C")
        .env_remove("GIT_PROTOCOL_FROM_USER")
        .envs(environment.iter().map(|(key, value)| (key, value)))
        .current_dir(home)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn git_refuses_every_other_transport_whatever_the_persons_configuration_allows() {
    let (home, locations) = locations();
    let environment = git_environment(&locations, None, None);
    let remote = home.path().join("remote.git");
    let made = git(
        home.path(),
        &[],
        &["init", "--quiet", "--bare", remote.to_str().unwrap()],
    );
    assert!(made.status.success(), "{made:?}");
    for reached in [
        remote.to_str().unwrap().to_owned(),
        format!("file://{}", remote.display()),
    ] {
        let listed = git(home.path(), &environment, &["ls-remote", &reached]);
        assert!(
            listed.status.success(),
            "{reached}: {}",
            String::from_utf8_lossy(&listed.stderr)
        );
    }
    for (refused, transport) in [
        ("http://127.0.0.1:9/apps.git", "http"),
        ("git://127.0.0.1:9/apps.git", "git"),
        ("ftp://me:secret@127.0.0.1:9/apps.git", "ftp"),
        ("ext::sh -c false", "ext"),
        ("fake::127.0.0.1/apps.git", "fake"),
    ] {
        let listed = git(home.path(), &environment, &["ls-remote", refused]);
        let said = String::from_utf8_lossy(&listed.stderr);
        assert!(!listed.status.success(), "{refused}");
        assert!(
            said.contains(&format!("transport '{transport}' not allowed")),
            "{refused}: {said}"
        );
    }
}

fn redirecting_server(location: &'static str) -> (String, std::thread::JoinHandle<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
            request.push_str(&line);
        }
        if !request.starts_with("GET ") {
            return false;
        }
        let mut stream = stream;
        let _ = write!(
            stream,
            "HTTP/1.1 301 Moved Permanently\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        true
    });
    (format!("http://{address}"), server)
}

#[test]
fn a_redirect_is_refused_and_its_target_named() {
    let (home, locations) = locations();
    let (server, served) = redirecting_server(
        "http://me:secret@elsewhere.invalid/team/apps.git/info/refs?service=git-upload-pack",
    );
    let trace = Trace::create_in(home.path()).unwrap();
    // The test server cannot speak TLS, so plain HTTP stands in for HTTPS
    // here; everything else is the environment every remote command gets.
    let environment: Vec<_> = git_environment(&locations, None, Some(trace.path()))
        .into_iter()
        .map(|(key, value)| {
            if key == "GIT_ALLOW_PROTOCOL" {
                (key, "http".into())
            } else {
                (key, value)
            }
        })
        .collect();
    let address = format!("{server}/team/apps");
    let listed = git(home.path(), &environment, &["ls-remote", &address]);
    // Should Git never have connected, the server is released.
    let _ = TcpStream::connect(server.trim_start_matches("http://"));
    assert!(served.join().unwrap(), "Git asked the server");
    let said = String::from_utf8_lossy(&listed.stderr);
    assert!(!listed.status.success(), "the redirect was not followed");
    assert!(said.contains("301"), "{said}");
    assert!(!said.contains("elsewhere.invalid"), "{said}");
    assert_eq!(
        trace.redirect(&address).as_deref(),
        Some("http://elsewhere.invalid/team/apps.git"),
        "{}",
        fs::read_to_string(trace.path()).unwrap()
    );
}

#[test]
fn a_redirect_target_is_read_from_any_traced_redirection_and_nothing_else() {
    let address = "https://example.invalid/team/apps";
    let traced = |status: &str, location: &str| {
        format!(
            "12:00:00.000000 http.c:804              => Send header: GET /team/apps/info/refs?service=git-upload-pack HTTP/1.1\n\
             12:00:00.000001 http.c:804              <= Recv header: {status}\n\
             12:00:00.000002 http.c:804              <= Recv header: {location}\n\
             12:00:00.000003 http.c:804              <= Recv header:\n"
        )
    };
    for (status, location, expected) in [
        (
            "HTTP/1.1 301 Moved Permanently",
            "Location: https://example.invalid/team/apps.git/info/refs?service=git-upload-pack",
            Some("https://example.invalid/team/apps.git"),
        ),
        (
            "HTTP/2 302",
            "location: /moved/apps.git/info/refs?service=git-receive-pack",
            Some("https://example.invalid/moved/apps.git"),
        ),
        (
            "HTTP/1.1 307 Temporary Redirect",
            "Location: //mirror.invalid/apps.git/info/refs?service=git-upload-pack",
            Some("https://mirror.invalid/apps.git"),
        ),
        (
            "HTTP/1.1 308 Permanent Redirect",
            "Location: https://me:secret@elsewhere.invalid/apps",
            Some("https://elsewhere.invalid/apps"),
        ),
        (
            "HTTP/1.1 401 Unauthorized",
            "Location: https://x.invalid/",
            None,
        ),
        ("HTTP/1.1 200 OK", "Content-Type: text/plain", None),
        ("HTTP/1.1 301 Moved Permanently", "Content-Length: 0", None),
        (
            "HTTP/1.1 301 Moved Permanently",
            "Location: https://x.invalid/apps”. MARK y",
            None,
        ),
        (
            "HTTP/1.1 301 Moved Permanently",
            "Location: https://x.invalid/my apps",
            None,
        ),
    ] {
        assert_eq!(
            redirect_target(&traced(status, location), address).as_deref(),
            expected,
            "{status} {location}"
        );
    }
    assert_eq!(redirect_target("", address), None);
    let said = redirect_message("https://example.invalid/team/apps.git");
    assert!(
        said.contains("https://example.invalid/team/apps.git"),
        "{said}"
    );
    assert!(said.contains("add it again"), "{said}");
}

#[test]
fn a_trace_file_is_the_accounts_alone_and_goes_with_its_command() {
    let directory = tempfile::tempdir().unwrap();
    let first = Trace::create_in(directory.path()).unwrap();
    let second = Trace::create_in(directory.path()).unwrap();
    assert_ne!(first.path(), second.path());
    let mode = fs::metadata(first.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(first.redirect("https://example.invalid/apps"), None);
    let path = first.path().to_owned();
    drop(first);
    assert!(!path.exists());
}

#[test]
fn suppressing_external_helpers_clears_generic_and_url_scoped_git_helpers() {
    let (home, locations) = locations();
    let apps = name("apps");
    let seeddesk_helper = Path::new("/opt/seeddesk/mutator");
    let marker = home.path().join("external-helper-ran");
    let global = home.path().join("gitconfig");
    seeddesk_atomic_file::write(
        &global,
        format!(
            "[credential]\n\thelper = !touch '{}' && echo username=u && echo password=p\n\
             [credential \"https://github.com\"]\n\thelper = !touch '{}' && echo username=u && echo password=p\n",
            marker.display(),
            marker.display()
        ),
    )
    .unwrap();

    let run_fill = |external_helpers| {
        let environment = git_environment_with_helpers(
            &locations,
            Some((&apps, seeddesk_helper)),
            None,
            external_helpers,
        );
        let mut child = Command::new("git")
            .args(["credential", "fill"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("HOME", home.path())
            .env("LC_ALL", "C")
            .envs(environment.iter().map(|(key, value)| (key, value)))
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"protocol=https\nhost=github.com\n\n")
            .unwrap();
        child.wait_with_output().unwrap()
    };

    let allowed = run_fill(ExternalCredentialHelpers::Allow);
    assert!(allowed.status.success(), "{allowed:?}");
    assert!(
        marker.exists(),
        "baseline must exercise the URL-scoped helper"
    );
    fs::remove_file(&marker).unwrap();

    // Suppressed: neither generic nor URL-scoped external helpers run.
    let suppressed = run_fill(ExternalCredentialHelpers::Suppress);
    assert!(!suppressed.status.success(), "{suppressed:?}");
    assert!(
        !marker.exists(),
        "suppressing external helpers must stop URL-scoped helpers from waking a locked keyring"
    );

    // A repository with a SeedDesk-kept sign-in still emits SeedDesk's own helper.
    configuration::add(
        &locations,
        &format!("https://me:{TOKEN}@example.invalid/apps.git"),
        None,
    )
    .unwrap();
    let kept = variables(&git_environment_with_helpers(
        &locations,
        Some((&apps, seeddesk_helper)),
        None,
        ExternalCredentialHelpers::Suppress,
    ));
    assert_eq!(kept["GIT_CONFIG_COUNT"], "3");
    assert_eq!(
        kept["GIT_CONFIG_VALUE_2"],
        "!'/opt/seeddesk/mutator' --seeddesk-app-repository-credential apps"
    );
}
