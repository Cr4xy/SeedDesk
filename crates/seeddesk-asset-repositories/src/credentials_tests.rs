use super::*;
use crate::configuration;
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
};

const TOKEN: &str = "ghp_secret0123456789";

fn locations() -> (tempfile::TempDir, Locations) {
    let home = tempfile::tempdir().unwrap();
    let locations = Locations::under_home(home.path());
    (home, locations)
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn name(text: &str) -> RepositoryName {
    RepositoryName::parse(text).unwrap()
}

fn signin(username: &str, password: Option<&str>) -> Option<Signin> {
    Some(Signin {
        username: username.to_owned(),
        password: password.map(str::to_owned),
    })
}

#[test]
fn a_sign_in_is_taken_out_of_an_http_address_and_every_other_address_is_kept_whole() {
    for (url, clean, expected) in [
        (
            "https://me:tok@example.invalid/team/apps.git",
            "https://example.invalid/team/apps.git",
            signin("me", Some("tok")),
        ),
        (
            "HTTP://tok@example.invalid:8080/apps",
            "HTTP://example.invalid:8080/apps",
            signin("tok", None),
        ),
        (
            "https://u%40x:p%3Aw%2F@example.invalid/apps",
            "https://example.invalid/apps",
            signin("u@x", Some("p:w/")),
        ),
        (
            "https://a:b@c@example.invalid",
            "https://example.invalid",
            signin("a", Some("b@c")),
        ),
        (
            "https://@example.invalid/apps.git",
            "https://example.invalid/apps.git",
            None,
        ),
        (
            "https://example.invalid/team/a@b.git",
            "https://example.invalid/team/a@b.git",
            None,
        ),
        (
            "git@example.invalid:me/tools.git",
            "git@example.invalid:me/tools.git",
            None,
        ),
        (
            "ssh://me@example.invalid/tools.git",
            "ssh://me@example.invalid/tools.git",
            None,
        ),
        ("file:///srv/a@b/apps.git", "file:///srv/a@b/apps.git", None),
        ("/srv/a@b/apps.git", "/srv/a@b/apps.git", None),
    ] {
        assert_eq!(
            separate(url).unwrap(),
            (clean.to_owned(), expected),
            "{url}"
        );
    }
    for refused in [
        "https://me:tok%0A@example.invalid/apps.git",
        "https://me%00:tok@example.invalid/apps.git",
        "https://me:%FF@example.invalid/apps.git",
        "https://me:tok@/apps.git",
    ] {
        assert!(separate(refused).is_err(), "{refused}");
    }
}

#[test]
fn a_shown_text_keeps_no_sign_in_of_any_http_address_in_it() {
    let said = format!(
        "fatal: unable to access 'https://me:{TOKEN}@example.invalid/apps.git/': 403\n\
         then http://{TOKEN}@other.invalid\n\
         and git@example.invalid:me/tools.git"
    );
    let shown = redact(&said);
    assert!(!shown.contains(TOKEN), "{shown}");
    assert_eq!(
        shown,
        "fatal: unable to access 'https://example.invalid/apps.git/': 403\n\
         then http://other.invalid\n\
         and git@example.invalid:me/tools.git"
    );
    let plain = "ssh://me@example.invalid/x and https://example.invalid/a@b";
    assert!(matches!(redact(plain), Cow::Borrowed(_)));
    let other = format!(
        "ftp://me:{TOKEN}@example.invalid/apps.git and ssh://git:{TOKEN}@example.invalid/x"
    );
    assert_eq!(
        redact(&other),
        "ftp://example.invalid/apps.git and ssh://example.invalid/x",
        "a password in any address is taken out"
    );
    assert!(holds_signin(&other));
    let refused = separate(&format!("ftp://me:{TOKEN}@example.invalid/apps.git")).unwrap_err();
    assert!(!refused.contains(TOKEN), "{refused}");
    let run_on =
        format!("could not read Password for 'https://{TOKEN}@example.invalid': no prompt");
    assert!(!redact(&run_on).contains(TOKEN), "{}", redact(&run_on));
}

#[test]
fn a_sign_in_beside_any_character_is_redacted_without_a_panic() {
    let address = format!("https://me:{TOKEN}@example.invalid/apps.git");
    for (before, after) in [
        ("“", "”"),
        ("«", "»"),
        ("‘", "’"),
        ("„", "“"),
        ("ä", "ß"),
        ("日本", "語"),
        ("🙂", "🙂"),
        ("\u{a0}", "\u{2028}"),
    ] {
        let said = format!("{before}{address}{after}");
        let shown = redact(&said);
        assert!(!shown.contains(TOKEN), "{shown}");
        assert!(shown.starts_with(before), "{shown}");
    }
    // Every character at every position of a short text holding an address.
    let text: Vec<char> = format!("“{address}” x").chars().collect();
    for position in 0..=text.len() {
        for inserted in ['“', '«', 'ä', '🙂', '@', ':', '/', '\n', ' '] {
            let mut said = text.clone();
            said.insert(position, inserted);
            let said: String = said.into_iter().collect();
            let _ = redact(&said);
            let _ = separate(&said);
            let _ = holds_signin(&said);
        }
    }
}

#[test]
fn an_address_whose_sign_in_detection_sees_but_separation_cannot_reach_is_refused() {
    for url in [
        format!(" https://me:{TOKEN}@example.invalid/apps.git"),
        format!("\thttps://me:{TOKEN}@example.invalid/apps.git"),
        format!("x https://me:{TOKEN}@example.invalid/apps.git"),
        format!("https://example.invalid/apps.git?next=https://me:{TOKEN}@elsewhere.invalid/"),
    ] {
        assert!(holds_signin(&url), "{url}");
        let refused = separate(&url).unwrap_err();
        assert!(!refused.contains(TOKEN), "{refused}");
    }
    // Space after the address ends nothing early: the sign-in is taken out.
    let (clean, signin) =
        separate(&format!("https://me:{TOKEN}@example.invalid/apps.git ")).unwrap();
    assert_eq!(clean, "https://example.invalid/apps.git ");
    assert!(!holds_signin(&clean));
    assert_eq!(signin.unwrap().password.as_deref(), Some(TOKEN));
}

#[test]
fn empty_userinfo_is_taken_out_and_nothing_is_kept_for_it() {
    for url in [
        "https://@example.invalid/apps.git",
        "https://:@example.invalid/apps.git",
    ] {
        assert!(holds_signin(url), "{url}");
        let (clean, signin) = separate(url).unwrap();
        assert_eq!(clean, "https://example.invalid/apps.git", "{url}");
        assert_eq!(signin, None, "{url}");
    }
    assert_eq!(
        separate("https://me:@example.invalid/apps.git").unwrap().1,
        signin("me", Some(""))
    );
    assert!(!holds_signin("https://example.invalid/a@b.git"));
    assert!(!holds_signin("git@example.invalid:me/tools.git"));
}

#[test]
fn every_sign_in_separate_takes_out_is_one_redact_finds() {
    // Every printable character an authority may hold, and one beyond ASCII.
    let password: String = (' '..='~')
        .filter(|character| !matches!(character, '/' | '?' | '#'))
        .chain(['ä'])
        .collect();
    let url = format!("https://me:{password}@example.invalid/team/apps.git");
    let (clean, signin) = separate(&url).unwrap();
    assert_eq!(clean, "https://example.invalid/team/apps.git");
    assert_eq!(signin.unwrap().username, "me");
    assert_eq!(redact(&url), clean);
    for said in [
        format!("fatal: unable to access '{url}/': 403"),
        format!(
            "[remote \"origin\"]\n\turl = {url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        ),
    ] {
        let shown = redact(&said);
        assert!(!shown.contains("me:"), "{shown}");
        assert!(!shown.contains("ä"), "{shown}");
        assert!(shown.contains(&clean), "{shown}");
    }
}

#[test]
fn an_added_address_keeps_its_sign_in_apart_in_owner_only_files() {
    let (_home, locations) = locations();
    let url = format!("https://me:{TOKEN}@example.invalid/team/apps.git");
    let entry = configuration::add(&locations, &url, None).unwrap();
    assert_eq!(entry.url, "https://example.invalid/team/apps.git");
    assert_eq!(entry.name, name("apps"));
    let list = fs::read_to_string(locations.configuration()).unwrap();
    assert!(!list.contains(TOKEN), "{list}");
    let kept = read(&locations).unwrap();
    assert_eq!(
        kept.repositories[&entry.name],
        Credential {
            url: entry.url.clone(),
            username: "me".to_owned(),
            password: Some(TOKEN.to_owned()),
        }
    );
    assert!(!format!("{kept:?}").contains(TOKEN));
    assert_eq!(mode(locations.configuration_directory()), 0o700);
    assert_eq!(mode(locations.configuration()), 0o600);
    assert_eq!(mode(&locations.credentials()), 0o600);

    let again = configuration::add(&locations, "https://example.invalid/team/apps.git", None);
    assert!(
        matches!(&again, Err(configuration::ChangeError::AlreadyListed(listed)) if listed == &entry.name),
        "{again:?}"
    );
    let renewed = configuration::add(
        &locations,
        "https://me:renewed@example.invalid/team/apps.git",
        None,
    )
    .unwrap();
    assert_eq!(renewed, entry, "adding it again with a sign-in renews it");
    assert_eq!(
        read(&locations).unwrap().repositories[&entry.name]
            .password
            .as_deref(),
        Some("renewed")
    );
    assert_eq!(
        configuration::read(&locations).unwrap().repositories,
        vec![entry.clone()]
    );
    let refused = configuration::add(
        &locations,
        "https://me:tok%0A@example.invalid/other.git",
        None,
    )
    .unwrap_err();
    assert!(
        matches!(refused, configuration::ChangeError::Signin(_)),
        "{refused:?}"
    );
    assert_eq!(
        configuration::read(&locations).unwrap().repositories.len(),
        1
    );
}

#[test]
fn a_repository_added_again_keeps_a_sign_in_only_for_the_same_address() {
    let mut credentials = Credentials::default();
    let apps = name("apps");
    keep_for_added(
        &mut credentials,
        &apps,
        "https://example.invalid/apps.git",
        signin("me", Some("one")),
    );
    keep_for_added(
        &mut credentials,
        &apps,
        "https://example.invalid/apps.git",
        None,
    );
    assert_eq!(
        credentials.repositories[&apps].password.as_deref(),
        Some("one")
    );
    keep_for_added(
        &mut credentials,
        &apps,
        "https://example.invalid/apps.git",
        signin("me", Some("two")),
    );
    assert_eq!(
        credentials.repositories[&apps].password.as_deref(),
        Some("two")
    );
    keep_for_added(
        &mut credentials,
        &apps,
        "https://elsewhere.invalid/apps.git",
        None,
    );
    assert!(credentials.repositories.is_empty());
}

#[test]
fn a_sign_in_is_forgotten_only_once_its_repository_is_no_longer_listed() {
    let (_home, locations) = locations();
    let entry =
        configuration::add(&locations, "https://me:tok@example.invalid/apps.git", None).unwrap();
    forget_unlisted(&locations, &entry.name).unwrap();
    assert!(read(&locations)
        .unwrap()
        .repositories
        .contains_key(&entry.name));
    configuration::remove(&locations, &entry.name).unwrap();
    assert!(read(&locations)
        .unwrap()
        .repositories
        .contains_key(&entry.name));
    forget_unlisted(&locations, &entry.name).unwrap();
    assert!(read(&locations).unwrap().repositories.is_empty());
}

fn write_open(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
}

#[test]
fn a_sign_in_neither_listed_nor_kept_for_a_clone_is_forgotten() {
    let (_home, locations) = locations();
    configuration::add(&locations, "https://me:tok@example.invalid/apps.git", None).unwrap();
    // What an add whose list write failed leaves behind, and the sign-in of a
    // removed repository whose clone is still kept.
    let held = lock::acquire(
        &lock::configuration_lock(&locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .unwrap();
    change_locked(&locations, |credentials| {
        for leftover in ["retiring", "orphan"] {
            credentials.repositories.insert(
                name(leftover),
                Credential::new(
                    "https://example.invalid/x.git",
                    signin("me", Some("x")).unwrap(),
                ),
            );
        }
    })
    .unwrap();
    drop(held);
    fs::create_dir_all(locations.clone_directory(&name("retiring"))).unwrap();
    forget_orphans(&locations).unwrap();
    let names: Vec<_> = read(&locations)
        .unwrap()
        .repositories
        .into_keys()
        .map(|name| name.as_str().to_owned())
        .collect();
    assert_eq!(
        names,
        ["apps", "retiring"],
        "a sign-in neither listed nor kept for a clone is forgotten"
    );
}

#[test]
fn git_is_given_the_helper_only_for_a_repository_with_a_kept_sign_in() {
    let (_home, locations) = locations();
    let apps = name("apps");
    let helper = Path::new("/opt/Seed Desk/it's/mutator");
    let git_environment = |name: &RepositoryName| {
        crate::remote::git_environment(&locations, Some((name, helper)), None)
    };
    let gives_helper = |environment: &[(OsString, OsString)]| {
        environment
            .iter()
            .any(|(_, value)| value.to_string_lossy().contains(HELPER_ARGUMENT))
    };
    assert!(!gives_helper(&git_environment(&apps)));
    configuration::add(&locations, "https://me:tok@example.invalid/apps.git", None).unwrap();
    let environment = git_environment(&apps);
    let value = |key: &str| {
        environment
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.to_str().unwrap().to_owned())
    };
    assert_eq!(value("GIT_CONFIG_COUNT").as_deref(), Some("3"));
    assert_eq!(
        value("GIT_CONFIG_KEY_1").as_deref(),
        Some("credential.helper")
    );
    assert_eq!(
        value("GIT_CONFIG_VALUE_1").as_deref(),
        Some(""),
        "the person's helpers are emptied first"
    );
    assert_eq!(
        value("GIT_CONFIG_KEY_2").as_deref(),
        Some("credential.helper")
    );
    assert_eq!(
        value("GIT_CONFIG_VALUE_2").as_deref(),
        Some("!'/opt/Seed Desk/it'\\''s/mutator' --seeddesk-app-repository-credential apps")
    );
    assert_eq!(
        value(CREDENTIALS_VARIABLE).map(PathBuf::from),
        Some(locations.credentials())
    );
    assert!(environment
        .iter()
        .all(|(_, value)| !value.to_string_lossy().contains("tok")));
    assert!(!gives_helper(&git_environment(&name("other"))));
    write_open(&locations.credentials(), "{ damaged");
    assert!(
        !gives_helper(&git_environment(&name("other"))),
        "an unreadable file leaves Git to the person's own helpers"
    );
    let added = configuration::add(&locations, "git@example.invalid:me/tools.git", None);
    assert!(
        added.is_ok(),
        "an address without a sign-in is added whatever the credential file holds: {added:?}"
    );
    let refused = configuration::add(&locations, "https://me:x@example.invalid/more.git", None);
    assert!(
        matches!(refused, Err(configuration::ChangeError::Credentials(_))),
        "{refused:?}"
    );
    assert_eq!(
        configuration::read(&locations).unwrap().repositories.len(),
        2
    );
}

fn helper(arguments: &[&str], file: &Path, request: &str) -> (String, String) {
    let arguments: Vec<String> = arguments.iter().map(|text| (*text).to_owned()).collect();
    let mut answer = Vec::new();
    let mut errors = Vec::new();
    assert_eq!(
        run_helper(
            &arguments,
            Some(file),
            request.as_bytes(),
            &mut answer,
            &mut errors
        ),
        0
    );
    (
        String::from_utf8(answer).unwrap(),
        String::from_utf8(errors).unwrap(),
    )
}

#[test]
fn the_helper_answers_only_get_for_the_address_it_was_saved_with() {
    let (_home, locations) = locations();
    configuration::add(
        &locations,
        "https://me:tok@Example.Invalid:8443/apps.git",
        None,
    )
    .unwrap();
    configuration::add(&locations, "https://bare@example.invalid/bare.git", None).unwrap();
    let file = locations.credentials();
    let before = fs::read(&file).unwrap();
    let get = |request: &str| helper(&["apps", "get"], &file, request).0;
    assert_eq!(
        get("protocol=https\nhost=example.invalid:8443\npath=apps.git\n\n"),
        "username=me\npassword=tok\n"
    );
    assert_eq!(
        get("protocol=https\nhost=example.invalid:8443\nusername=me\n\n"),
        "username=me\npassword=tok\n"
    );
    for elsewhere in [
        "protocol=http\nhost=example.invalid:8443\n\n",
        "protocol=https\nhost=example.invalid\n\n",
        "protocol=https\nhost=attacker.invalid:8443\n\n",
        "protocol=https\nhost=example.invalid:8443\nusername=someone\n\n",
        "host=example.invalid:8443\n\n",
    ] {
        assert_eq!(get(elsewhere), "", "{elsewhere}");
    }
    assert_eq!(
        helper(
            &["bare", "get"],
            &file,
            "protocol=https\nhost=example.invalid\n\n"
        )
        .0,
        "username=bare\npassword=\n",
        "a token named as the user gets the empty password Enter would give"
    );
    assert_eq!(
        helper(
            &["missing", "get"],
            &file,
            "protocol=https\nhost=example.invalid\n\n"
        )
        .0,
        ""
    );
    for operation in ["store", "erase"] {
        let request = "protocol=https\nhost=example.invalid:8443\nusername=me\npassword=new\n\n";
        assert_eq!(
            helper(&["apps", operation], &file, request),
            (String::new(), String::new())
        );
    }
    assert_eq!(
        fs::read(&file).unwrap(),
        before,
        "nothing is stored or erased"
    );

    // A sign-in an earlier SeedDesk kept for an `http://` address.
    let earlier = locations.configuration_directory().join("earlier.json");
    write_open(
        &earlier,
        r#"{"schema": 1, "repositories": {"plain": {"url": "http://example.invalid/plain.git", "username": "me", "password": "tok"}}}"#,
    );
    assert_eq!(
        helper(
            &["plain", "get"],
            &earlier,
            "protocol=http\nhost=example.invalid\n\n"
        )
        .0,
        "",
        "a sign-in is never answered for plain HTTP"
    );

    let damaged = locations.configuration_directory().join("damaged.json");
    write_open(&damaged, &format!("{{ \"{TOKEN}\""));
    let (answer, errors) = helper(&["apps", "get"], &damaged, "protocol=https\n\n");
    assert_eq!(answer, "");
    assert!(errors.contains("could not read the sign-ins"), "{errors}");
    assert!(!errors.contains(TOKEN), "{errors}");
    assert_eq!(helper_main(&["--other".to_owned()]), None);
}

/// Env var passing helper args when Git re-execs this test binary via a wrapper script.
/// Output goes through a dedicated fd saved by the script for Git because the Rust test harness
/// itself writes to stdout.
const HELPER_CHILD: &str = "SEEDDESK_TEST_CREDENTIAL_HELPER_ARGUMENTS";

#[test]
fn git_hands_over_the_kept_sign_in_and_never_asks_the_persons_own_helpers() {
    if let Some(arguments) = std::env::var_os(HELPER_CHILD) {
        let arguments: Vec<String> = arguments
            .to_str()
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(arguments[0], HELPER_ARGUMENT);
        let file = std::env::var_os(CREDENTIALS_VARIABLE).map(PathBuf::from);
        // SAFETY: the script opened descriptor 3 for this process and nothing
        // else in it uses that number.
        let mut answer = unsafe { <fs::File as std::os::fd::FromRawFd>::from_raw_fd(3) };
        let status = run_helper(
            &arguments[1..],
            file.as_deref(),
            io::stdin().lock(),
            &mut answer,
            &mut io::stderr().lock(),
        );
        assert_eq!(status, 0);
        return;
    }
    let (home, locations) = locations();
    configuration::add(
        &locations,
        &format!("https://me:{TOKEN}@example.invalid/apps.git"),
        None,
    )
    .unwrap();
    let scripts = home.path().join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    // Written by a child, so no descriptor open for writing in this process
    // can make running the script fail with `ETXTBSY` while another test forks.
    let script = |file: &str, body: &str| {
        let path = scripts.join(file);
        let mut writer = Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 0700 \"$1\"", "write-script"]) // atomic-write: exempt run only after this writer was waited for
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        assert!(writer.wait().unwrap().success());
        path
    };
    let asked = scripts.join("persons-helper-was-asked");
    let persons_helper = script(
        "persons-helper",
        &format!(
            "echo \"$1\" >> '{}'\necho username=person\necho password=persons-own", // atomic-write: exempt read only after the helper exited
            asked.display()
        ),
    );
    let argv = scripts.join("argv");
    let test_binary = std::env::current_exe().unwrap();
    let seeddesk_helper = script(
        "seeddesk helper",
        &format!(
            "printf '%s\\n' \"$0\" \"$@\" > '{}'\n\
             {HELPER_CHILD}=\"$(printf '%s\\n' \"$@\")\" \
             exec '{}' --exact credentials::tests::git_hands_over_the_kept_sign_in_and_never_asks_the_persons_own_helpers --test-threads=1 --quiet 3>&1 1>/dev/null", // atomic-write: exempt read only after the helper exited
            argv.display(),
            test_binary.display()
        ),
    );
    let global = home.path().join("gitconfig");
    seeddesk_atomic_file::write(
        &global,
        format!(
            "[credential]\n\thelper = {}\n[credential \"https://example.invalid\"]\n\thelper = {}\n",
            persons_helper.display(),
            persons_helper.display()
        ),
    )
    .unwrap();
    let environment =
        crate::remote::git_environment(&locations, Some((&name("apps"), &seeddesk_helper)), None);
    let credential = |operation: &str, input: &str| {
        let mut command = Command::new("git");
        command
            .args(["credential", operation])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("HOME", home.path())
            .envs(environment.iter().map(|(key, value)| (key, value)))
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git credential {operation}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let filled = credential(
        "fill",
        "protocol=https\nhost=example.invalid\npath=apps.git\n\n",
    );
    assert!(filled.contains("username=me\n"), "{filled}");
    assert!(filled.contains(&format!("password={TOKEN}\n")), "{filled}");
    credential(
        "approve",
        &format!("protocol=https\nhost=example.invalid\nusername=me\npassword={TOKEN}\n\n"),
    );
    credential(
        "reject",
        &format!("protocol=https\nhost=example.invalid\nusername=me\npassword={TOKEN}\n\n"),
    );
    assert!(
        !asked.exists(),
        "the person's own helper was asked: {}",
        fs::read_to_string(&asked).unwrap_or_default()
    );
    let started = fs::read_to_string(&argv).unwrap();
    assert!(
        started.ends_with("--seeddesk-app-repository-credential\napps\nerase\n"),
        "{started}"
    );
    assert!(!started.contains(TOKEN), "{started}");
}
