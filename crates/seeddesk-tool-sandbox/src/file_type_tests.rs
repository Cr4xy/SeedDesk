use super::*;
use std::{fs::File, os::unix::ffi::OsStrExt};

/// The system databases on every supported host, where GLib looks for them
/// when nothing says otherwise.
fn system() -> Vec<PathBuf> {
    vec!["/usr/local/share".into(), "/usr/share".into()]
}

/// A data directory whose MIME database defines `kind` for files ending in
/// `.suffix`, built by shared-mime-info as `update-mime-database` builds the
/// person's own: GLib reads a database only through the cache it writes.
fn data_directory(kind: &str, suffix: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let packages = directory.path().join("mime/packages");
    std::fs::create_dir_all(&packages).unwrap();
    seeddesk_atomic_file::write(
        packages.join("seeddesk-test.xml"),
        format!(
            r#"<?xml version="1.0"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="{kind}"><glob pattern="*.{suffix}"/></mime-type>
</mime-info>
"#
        )
        .as_bytes(),
    )
    .unwrap();
    let built = std::process::Command::new("/usr/bin/update-mime-database")
        .arg(directory.path().join("mime"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Its note that the directory is outside this process's search path.
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(built.success());
    directory
}

fn file(directory: &Path, name: &str, contents: &[u8]) -> File {
    seeddesk_atomic_file::write(directory.join(name), contents).unwrap();
    File::open(directory.join(name)).unwrap()
}

#[test]
fn a_file_without_an_extension_is_known_by_its_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let picture = file(
        directory.path(),
        "holiday",
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0",
    );
    assert_eq!(
        identify(
            &picture,
            OsStr::new("holiday"),
            &Databases::new(None, system()),
            &seeddesk_wait::Forever,
        ),
        Ok("image/png".to_owned())
    );
}

#[test]
fn the_persons_own_types_and_the_files_real_name_decide() {
    let home = data_directory("application/x-seeddesk-home", "seeddeskhome");
    let shared = data_directory("application/x-seeddesk-shared", "seeddeskshared");
    let databases = Databases::new(
        Some(home.path().to_owned()),
        [shared.path().to_owned()]
            .into_iter()
            .chain(system())
            .collect(),
    );
    let directory = tempfile::tempdir().unwrap();
    for (name, expected) in [
        ("notes.seeddeskhome", "application/x-seeddesk-home"),
        ("notes.seeddeskshared", "application/x-seeddesk-shared"),
        ("notes.md", "text/markdown"),
        ("notes", "text/plain"),
    ] {
        let text = file(directory.path(), name, b"Plain words.\n");
        assert_eq!(
            identify(&text, OsStr::new(name), &databases, &seeddesk_wait::Forever),
            Ok(expected.to_owned()),
            "{name}"
        );
    }
    let text = file(directory.path(), "notes.seeddeskhome", b"Plain words.\n");
    assert_eq!(
        identify(
            &text,
            OsStr::new("notes.seeddeskhome"),
            &Databases::new(None, system()),
            &seeddesk_wait::Forever,
        ),
        Ok("text/plain".to_owned())
    );
}

#[test]
fn the_detector_runs_sandboxed_on_the_file_under_its_real_name() {
    let home = data_directory("application/x-seeddesk-home", "seeddeskhome");
    let directory = tempfile::tempdir().unwrap();
    let report = file(directory.path(), "report.pdf", b"%PDF-1.4\n");
    let command = detector(
        &report,
        OsStr::new("report.pdf"),
        &Databases::new(
            Some(home.path().to_owned()),
            vec![
                "/usr/share".into(),
                directory.path().join("absent"),
                home.path().to_owned(),
            ],
        ),
    )
    .unwrap();
    let arguments: Vec<&OsStr> = command.get_args().collect();
    let position = |wanted: &str| {
        arguments
            .iter()
            .position(|argument| *argument == OsStr::new(wanted))
    };
    assert!(position("--unshare-all").is_some(), "{arguments:?}");
    assert!(position("--clearenv").is_some(), "{arguments:?}");
    // The check of what was bound comes first, and then the detector itself.
    let check = position("--").unwrap() + 1;
    assert_eq!(arguments[check..check + 2], ["/usr/bin/sh", "-c"]);
    let program = position(XDG_MIME).unwrap();
    assert!(program > check, "{arguments:?}");
    assert_eq!(
        &arguments[program..],
        [
            OsStr::new(XDG_MIME),
            OsStr::new("query"),
            OsStr::new("filetype"),
            OsStr::new("/input/report.pdf"),
        ]
    );
    // Nothing of the host's paths reaches the sandbox but the databases'.
    let host = directory.path().as_os_str().as_bytes();
    assert!(!arguments.iter().any(|argument| argument
        .as_bytes()
        .windows(host.len())
        .any(|window| window == host)));
    let environment: Vec<(&OsStr, &OsStr)> = arguments
        .windows(3)
        .filter(|window| window[0] == OsStr::new("--setenv"))
        .map(|window| (window[1], window[2]))
        .collect();
    let bound: Vec<&OsStr> = arguments
        .windows(3)
        .filter(|window| window[0] == OsStr::new("--ro-bind-fd"))
        .map(|window| window[2])
        .collect();
    assert_eq!(
        bound,
        ["/input/report.pdf", "/data/home/mime", "/data/2/mime"].map(OsStr::new)
    );
    for (name, value) in [
        ("PATH", "/usr/bin:/bin"),
        ("GNOME_DESKTOP_SESSION_ID", "SeedDesk"),
        ("GIO_USE_VFS", "local"),
        ("GIO_USE_VOLUME_MONITOR", "unix"),
        ("GSETTINGS_BACKEND", "memory"),
        ("XDG_DATA_HOME", "/data/home"),
        ("XDG_DATA_DIRS", "/usr/share:/data/2"),
    ] {
        assert!(
            environment.contains(&(OsStr::new(name), OsStr::new(value))),
            "{name}={value} in {environment:?}"
        );
    }
    assert_eq!(environment.len(), 7, "{environment:?}");
}

#[test]
fn without_any_database_glib_is_given_none_rather_than_its_defaults() {
    let directory = tempfile::tempdir().unwrap();
    let report = file(directory.path(), "report", b"");
    let command = detector(
        &report,
        OsStr::new("report"),
        &Databases::new(None, vec![directory.path().join("absent")]),
    )
    .unwrap();
    let arguments: Vec<&OsStr> = command.get_args().collect();
    assert!(arguments.windows(3).any(|window| window
        == [
            OsStr::new("--setenv"),
            OsStr::new("XDG_DATA_DIRS"),
            OsStr::new(DATABASES),
        ]));
    assert!(!arguments
        .iter()
        .any(|argument| *argument == OsStr::new("/data/home/mime")));
}

#[test]
fn a_directory_is_known_without_the_detector() {
    let directory = tempfile::tempdir().unwrap();
    let opened = File::open(directory.path()).unwrap();
    // No database is even looked at: the detector never runs.
    assert_eq!(
        identify(
            &opened,
            OsStr::new("anything"),
            &Databases::new(Some(directory.path().join("absent")), Vec::new()),
            &seeddesk_wait::Now,
        ),
        Ok("inode/directory".to_owned())
    );
}

#[test]
fn a_stuck_detector_is_stopped_and_explained_plainly() {
    let mut sandbox = ToolSandbox::new("/usr/bin/sleep");
    sandbox.arg("infinity");
    // The bound has passed: the detector is looked at once and stopped.
    let failure = run(sandbox.command().unwrap(), &seeddesk_wait::Now).unwrap_err();
    assert_eq!(failure, Failure::TimedOut);
    assert_eq!(
        failure.to_string(),
        "the file-type check took too long and was stopped"
    );
}

#[test]
fn an_answer_longer_than_any_type_stops_the_detector() {
    let sandbox = ToolSandbox::new("/usr/bin/yes");
    assert_eq!(
        run(sandbox.command().unwrap(), &seeddesk_wait::Forever).unwrap_err(),
        Failure::Unidentified
    );
}

#[test]
fn a_check_that_cannot_run_says_why() {
    let directory = tempfile::tempdir().unwrap();
    let report = file(directory.path(), "report", b"");
    let failure = identify(
        &report,
        OsStr::new("nested/report"),
        &Databases::new(None, system()),
        &seeddesk_wait::Forever,
    )
    .unwrap_err();
    assert!(
        matches!(&failure, Failure::Unavailable(reason) if reason.contains("one path component")),
        "{failure:?}"
    );
    assert!(failure
        .to_string()
        .starts_with("the file-type check could not run: "));
}

#[test]
fn the_databases_follow_the_xdg_base_directory_rules() {
    let read = |data_home: Option<&str>, home: Option<&str>, directories: Option<&str>| {
        Databases::from_environment(
            data_home.map(OsString::from),
            home.map(OsString::from),
            directories.map(OsString::from),
        )
    };
    let defaults = || -> Vec<PathBuf> { vec!["/usr/local/share/".into(), "/usr/share/".into()] };
    assert_eq!(
        read(Some("/data/home"), Some("/home/person"), None),
        Databases::new(Some("/data/home".into()), defaults())
    );
    for ignored in [None, Some(""), Some("relative")] {
        assert_eq!(
            read(ignored, Some("/home/person"), Some("")),
            Databases::new(Some("/home/person/.local/share".into()), defaults()),
            "{ignored:?}"
        );
    }
    assert_eq!(read(None, None, None), Databases::new(None, defaults()));
    assert_eq!(
        read(None, None, Some("/opt/share:relative::/usr/share")),
        Databases::new(None, vec!["/opt/share".into(), "/usr/share".into()])
    );
}

fn relations(aliases: &str, subclasses: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let mime = directory.path().join("mime");
    std::fs::create_dir_all(&mime).unwrap();
    seeddesk_atomic_file::write(mime.join("aliases"), aliases.as_bytes()).unwrap();
    seeddesk_atomic_file::write(mime.join("subclasses"), subclasses.as_bytes()).unwrap();
    directory
}

#[test]
fn a_program_is_an_executable_type_or_a_kind_of_one() {
    let system = relations(
        "application/x-sh application/x-shellscript\napplication/x-jar application/java-archive\n",
        "application/x-shellscript application/x-executable\n\
         application/x-shellscript text/plain\n\
         text/x-python3 text/x-python\n\
         text/x-python application/x-executable\n\
         application/x-java-archive application/zip\n\
         image/png application/octet-stream\n",
    );
    let databases = Databases::new(None, vec![system.path().to_path_buf()]);
    for program in [
        "application/x-executable",
        "application/x-sharedlib",
        "application/x-pie-executable",
        "application/x-shellscript",
        "application/x-sh",
        "text/x-python3",
        "application/x-java-archive",
        "application/x-jar",
    ] {
        assert!(is_program(program, &databases), "{program}");
    }
    for document in [
        "application/pdf",
        "image/png",
        "text/plain",
        "application/zip",
        "application/octet-stream",
    ] {
        assert!(!is_program(document, &databases), "{document}");
    }
}

#[test]
fn the_persons_own_database_can_add_a_kind_of_program_and_a_loop_ends() {
    let home = relations(
        "",
        "application/x-mine text/x-mine\ntext/x-mine application/x-executable\n",
    );
    let system = relations("", "a/one a/two\na/two a/one\n");
    let databases = Databases::new(
        Some(home.path().to_path_buf()),
        vec![system.path().to_path_buf(), "/nonexistent-data".into()],
    );
    assert!(is_program("application/x-mine", &databases));
    assert!(
        !is_program("a/one", &databases),
        "and a cycle is no program"
    );
    assert!(!is_program(
        "application/x-mine",
        &Databases::new(None, vec![system.path().to_path_buf()])
    ));
}

#[test]
fn a_file_its_usual_program_runs_is_a_windows_program_java_archive_or_appimage() {
    let system = relations(
        "application/x-ms-dos-executable application/x-msdownload\n\
         application/x-jar application/java-archive\n",
        "application/vnd.microsoft.portable-executable application/x-msdownload\n\
         application/x-dosexec application/x-msdownload\n\
         application/x-msdownload application/x-executable\n\
         application/java-archive application/zip\n\
         application/x-shellscript application/x-executable\n\
         application/msword application/x-ole-storage\n\
         application/x-msi application/x-ole-storage\n",
    );
    let databases = Databases::new(None, vec![system.path().to_path_buf()]);
    for runs in [
        "application/x-msdownload",
        "application/x-ms-dos-executable",
        "application/vnd.microsoft.portable-executable",
        "application/x-dosexec",
        "application/x-ms-ne-executable",
        "application/x-msi",
        "application/x-ms-shortcut",
        "application/x-bat",
        "application/x-mswinurl",
        "application/java-archive",
        "application/x-jar",
        "application/x-java-archive",
        "application/x-java-jnlp-file",
        "application/vnd.appimage",
        "application/x-iso9660-appimage",
    ] {
        assert!(runs_when_opened(runs, &databases), "{runs}");
    }
    // An Office document shares its container with an installer, a script is
    // shown as text by its usual program, and a package as an archive.
    for shown in [
        "application/x-ole-storage",
        "application/msword",
        "application/x-shellscript",
        "application/x-executable",
        "application/vnd.debian.binary-package",
        "application/zip",
        "text/plain",
    ] {
        assert!(!runs_when_opened(shown, &databases), "{shown}");
    }
}

#[test]
fn the_persons_own_database_can_add_a_kind_of_file_that_runs_when_opened() {
    let home = relations("", "application/x-mine application/x-java-archive\n");
    let databases = Databases::new(Some(home.path().to_path_buf()), Vec::new());
    assert!(runs_when_opened("application/x-mine", &databases));
    assert!(!runs_when_opened(
        "application/x-mine",
        &Databases::new(None, Vec::new())
    ));
}

#[test]
fn a_file_changed_before_its_check_is_explained_rather_than_unidentified() {
    use std::os::unix::process::ExitStatusExt;
    let refused = ExitStatus::from_raw(crate::CHANGED_STATUS << 8);
    assert_eq!(
        failure_of(refused, &seeddesk_wait::Forever),
        Failure::Unavailable("the file was changed before it could be checked".to_owned())
    );
    assert_eq!(
        failure_of(ExitStatus::from_raw(1 << 8), &seeddesk_wait::Forever),
        Failure::Unidentified
    );
}

#[test]
fn desktop_entry_ids_find_nested_entries_without_path_traversal() {
    let directory = tempfile::tempdir().unwrap();
    let applications = directory.path().join("applications");
    std::fs::create_dir_all(applications.join("vendor")).unwrap();
    let nested = applications.join("vendor/Reader.desktop");
    seeddesk_atomic_file::write(
        &nested,
        "[Desktop Entry]\nType=Application\nDBusActivatable=true\n",
    )
    .unwrap();
    assert_eq!(
        find_desktop_entry(
            "vendor-Reader.desktop",
            &Databases::new(None, vec![directory.path().to_owned()])
        ),
        Some(nested)
    );

    let traversed = applications.join("Reader.desktop");
    seeddesk_atomic_file::write(
        &traversed,
        "[Desktop Entry]\nType=Application\nDBusActivatable=true\n",
    )
    .unwrap();
    assert_eq!(
        find_desktop_entry(
            "vendor-..-Reader.desktop",
            &Databases::new(None, vec![directory.path().to_owned()])
        ),
        None
    );
}

#[test]
fn linked_desktop_entries_follow_only_bounded_regular_targets() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let applications = directory.path().join("applications");
    std::fs::create_dir(&applications).unwrap();
    let target = directory.path().join("exported.desktop");
    seeddesk_atomic_file::write(&target, "[Desktop Entry]\nType=Application\n").unwrap();
    let link = applications.join("reader.desktop");
    symlink(&target, &link).unwrap();
    let find = || {
        find_desktop_entry(
            "reader.desktop",
            &Databases::new(None, vec![directory.path().to_owned()]),
        )
    };
    assert_eq!(find(), Some(link.clone()));

    std::fs::OpenOptions::new()
        .write(true)
        .open(&target)
        .unwrap()
        .set_len(MAX_DESKTOP_ENTRY_BYTES + 1)
        .unwrap();
    assert_eq!(find(), None, "bound the target rather than the short link");
    std::fs::remove_file(&target).unwrap();
    assert_eq!(find(), None, "a dangling link is not an installed file");
    std::fs::create_dir(&target).unwrap();
    assert_eq!(find(), None, "a linked directory is not a desktop file");
    std::fs::remove_dir(&target).unwrap();
    symlink(&link, &target).unwrap();
    assert_eq!(find(), None, "the kernel bounds a cycle of symlinks");
}

#[test]
fn a_linked_user_override_precedes_a_lower_priority_desktop_file() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let user = directory.path().join("user");
    let system = directory.path().join("system");
    std::fs::create_dir_all(user.join("applications/vendor")).unwrap();
    std::fs::create_dir_all(system.join("applications")).unwrap();
    let target = directory.path().join("override.desktop");
    seeddesk_atomic_file::write(&target, "[Desktop Entry]\nType=Application\n").unwrap();
    let link = user.join("applications/vendor/Reader.desktop");
    symlink(&target, &link).unwrap();
    seeddesk_atomic_file::write(
        system.join("applications/vendor-Reader.desktop"),
        "[Desktop Entry]\nType=Application\n",
    )
    .unwrap();
    assert_eq!(
        find_desktop_entry(
            "vendor-Reader.desktop",
            &Databases::new(Some(user), vec![system])
        ),
        Some(link)
    );
}

fn entry(exec: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("applications")).unwrap();
    seeddesk_atomic_file::write(
        directory.path().join("applications/entry.desktop"),
        format!("[Desktop Entry]\nType=Application\nName=Entry\nExec={exec}\n"),
    )
    .unwrap();
    directory
}

fn runs_its_file(exec: &str) -> bool {
    let directory = entry(exec);
    let databases = Databases::new(None, vec![directory.path().to_owned()]);
    program_runs_its_file("entry.desktop", &databases)
}

#[test]
fn a_program_that_runs_its_file_is_known_by_its_command() {
    // Each command is written as it stands in the entry file: `\\` is the
    // key file's escaped backslash and `\n` a line break in the value.
    for runs in [
        r#"env "WINEPREFIX=/home/u/.wine" wine start /ProgIDOpen "hlpfile" %f"#,
        "wine start /unix %f",
        r#""/opt/cxoffice/bin/wine" --bottle "B" --cx-app foo.exe %f"#,
        "cautious-launcher %f /usr/bin/java -jar",
        "java -jar %f",
        "mono %U",
        "python3 %f",
        "/usr/bin/env -i A=b -u C -C /srv --unset D --chdir /srv -- wine64 %f",
        // What an unknown option of `env` starts is not known.
        "env -S viewer %f",
        "env --unset=A viewer %f",
        // Escapes are undone before the words are read.
        r"java\s-jar\s%f",
        // Stock openers of a file type that run it, and versioned names by
        // their family.
        "love %f",
        "/usr/bin/love %f",
        "/usr/bin/octave --gui %f",
        "python3.12 %f",
        "lua5.4 %f",
        "ksh93 %f",
        "guile-3.0 %f",
        "wine-9.0 %f",
        // A runtime runs a file wherever its command places it.
        "deno run %f",
        "go run %f",
        "dotnet run %f",
        "python3 --x=%f",
        "sbcl --script %f",
        "python3 -X dev %f",
        "java -cp lib -jar %f",
        "perl -I /usr/share/perl5 %f",
        // GLib appends the file to a command without a field code.
        "python3.12",
        "java -jar",
        // Flatpak's export names the original program in `--command`,
        // quoted or not.
        "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=love --file-forwarding org.love2d.love2d @@ %f @@",
        "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command='love' --file-forwarding org.love2d.love2d @@ %f @@",
        "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=/app/bin/octave --file-forwarding org.octave.Octave --gui @@ %f @@",
        "env BAMF_DESKTOP_FILE_HINT=/x.desktop /snap/bin/octave %f",
        // Shells and prefix commands start what they name.
        "sh -c 'viewer %f'",
        r#"sh -c "cd /x;python3 %f""#,
        "sh /usr/bin/wrapper %f",
        "gamemoderun wine %f",
        "prime-run python3 %f",
        // GLib drops quotes from inside a word.
        "'python3' %f",
        "py'th'on3 %f",
        r#""python3" "%f"x"#,
        "env 'python3' %f",
        "'/usr/bin/python3' '%U'",
        // GLib drops a backslash outside double quotes and SeedDesk's
        // launcher inside them; a backslash before a line break GLib drops
        // together with the line break.
        r"pyth\\on3 %f",
        r#""pyth\\on3" %f"#,
        r"pyth\\\non3 %f",
        // SeedDesk's launcher keeps a backslash before a line break as a
        // letter and divides at the line break; GLib divides there after an
        // escaped backslash.
        r"env A=1\\\nwine start /unix %f",
        r"env A=1\\\ndeno run %f",
        r"env A=1\\\\\nwine start /unix %f",
        r"env A=1\\\n%f x",
        // Quotes and escapes in env's own words leave unknown where they
        // end: GLib reads `A=x y` and then the file, or `%f` as env's
        // program, and SeedDesk's launcher reads `'A=1` and then the file.
        r"env A=x\\ y %f",
        r#"env A=\\"1 %f B=\\"y viewer"#,
        "env 'A=1 %f B=' viewer",
        // GLib reads `#` as a comment, which can hide the program;
        // SeedDesk's launcher sets a variable named `#`.
        r"#note\npython3 %f",
        "env #=1 python3 %f",
        r"env #x\n%f",
        // Both launchers drop an unknown field code; the file, the entry's
        // name, path or icon as the program; a file code anywhere beside a
        // runtime.
        "env pyth%xon3 %f",
        "%f",
        "env %f",
        r#"env "A=1 2" %f"#,
        "%c",
        "%k %f",
        "python3 %d",
        "python3 %n",
        // A value ends at a NUL, leaving a bare `env`, which GLib starts
        // with the file as its program.
        "env\0x",
        // A runtime that runs an installed program runs its file too, and
        // GLib starts `java <file>`, `env <file>` and, for an empty command,
        // the file itself.
        "python3 /usr/share/app/app.py %f",
        "java -jar /opt/app.jar %f",
        "sh -c 'steam %U'",
        "python3 -m tool %f",
        "java",
        "env",
        "",
    ] {
        assert!(runs_its_file(runs), "{runs}");
    }
    for shows in [
        "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=gimp org.gimp.GIMP %U",
        "env BAMF_DESKTOP_FILE_HINT=/x.desktop /snap/bin/x %U",
        "gimp-2.10 %U",
        // Flatpak without `--command` names no runner.
        "flatpak run org.example.App %f",
        // No field code, but no runner either.
        "gcr-viewer",
        "pkexec mintsources",
        // Audacity's own line: the family of `x11` is `x`, no runner.
        "env GDK_BACKEND=x11 audacity %F",
        "nemo computer:///",
        "viewer --geometry=80x24 %f",
        "viewer '%f'",
    ] {
        assert!(!runs_its_file(shows), "{shows}");
    }
}

#[test]
fn a_commands_names_are_read_as_either_launcher_spells_them() {
    let read =
        |command: &str, entry_name: Option<&str>, joined: bool| names(command, entry_name, joined);
    // GLib drops quotes inside a word.
    assert_eq!(read("py'th'on3", None, true), ["python3"]);
    // GLib drops a backslash outside double quotes, SeedDesk's launcher one
    // inside them.
    assert_eq!(read(r#""pyth\on3""#, None, true), ["python3"]);
    // A backslash before a line break: GLib joins, SeedDesk's launcher
    // divides.
    assert_eq!(read("pyth\\\non3", None, true), ["python3"]);
    assert_eq!(read("pyth\\\non3", None, false), ["pyth", "on3"]);
    // An unknown field code vanishes, and a field code takes even a quote.
    assert_eq!(read("pyth%xon3", None, true), ["python3"]);
    assert_eq!(read(r#"%"python3"#, None, true), ["python3"]);
    // `%c` is the entry's name, joined to the text around it; without one
    // it vanishes.
    assert_eq!(read("%cthon3", Some("py"), true), ["python3"]);
    assert_eq!(read("%cthon3", None, true), ["thon3"]);
    // A name stands alone beside `=`, `:` or `;`.
    assert_eq!(read("--command=love", None, true), ["--command", "love"]);
    assert_eq!(read("a;python3", None, true), ["a", "python3"]);
    // An option stays an option, never a runner's short name.
    assert_eq!(read("-R", None, true), ["-R"]);
    assert!(!is_runner("-R"));
    assert!(is_runner("R"));
}

#[test]
fn a_versioned_name_belongs_to_its_family() {
    for (name, its_family) in [
        ("python3.12", "python"),
        ("pypy3.10", "pypy"),
        ("lua5.4", "lua"),
        ("perl5.38.2", "perl"),
        ("tclsh8.6", "tclsh"),
        ("ksh93", "ksh"),
        ("guile-3.0", "guile"),
        ("wine-9.0", "wine"),
        ("x11", "x"),
        ("box64", "box"),
        ("gimp-2.10", "gimp"),
        ("viewer", "viewer"),
        ("run_", "run_"),
    ] {
        assert_eq!(family(name), its_family, "{name}");
    }
    // A runner named with its number keeps its exact match, and a family
    // that is no runner stays unmatched.
    assert!(is_runner("box64"));
    assert!(is_runner("/usr/bin/python3.12"));
    assert!(!is_runner("gimp-2.10"));
    assert!(!is_runner("x11"));
}

#[test]
fn wines_own_identities_run_their_files_without_an_entry() {
    let none = Databases::new(None, Vec::new());
    for wines in [
        "wine.desktop",
        "wine-extension-hlp.desktop",
        "wine-mime-msi.desktop",
    ] {
        assert!(program_runs_its_file(wines, &none), "{wines}");
    }
    for other in ["winery.desktop", "org.example.Viewer.desktop", ""] {
        assert!(!program_runs_its_file(other, &none), "{other}");
    }
}

#[test]
fn only_a_readable_entrys_own_command_is_judged() {
    let directory = entry("viewer %f");
    let databases = Databases::new(None, vec![directory.path().to_owned()]);
    let path = directory.path().join("applications/entry.desktop");
    let judged = |text: &[u8]| {
        seeddesk_atomic_file::write(&path, text).unwrap();
        program_runs_its_file("entry.desktop", &databases)
    };
    assert!(judged(b"[Desktop Entry]\nExec = wine %f\n"));
    assert!(
        !judged(b"[Desktop Entry]\nExec=viewer %f\n[Desktop Action run]\nExec=wine %f\n"),
        "an action's command opens no file"
    );
    assert!(!judged(b"[Desktop Entry]\nName=No command\n"));
    // What a copy that is not UTF-8 starts cannot be told; GLib starts it.
    assert!(judged(b"[Desktop Entry]\nExec=wine %f\nName=\xff\n"));
    let mut long = b"[Desktop Entry]\nExec=wine %f\n".to_vec();
    long.resize(usize::try_from(MAX_DESKTOP_ENTRY_BYTES).unwrap() + 1, b'#');
    assert!(!judged(&long));
    // SeedDesk's launcher trims Unicode whitespace and starts the second
    // command; GLib trims ASCII whitespace and starts the first.
    assert!(judged(
        "[Desktop Entry]\nExec=viewer %f\n\u{a0}Exec=python3 %f\n".as_bytes()
    ));
    assert!(judged(
        "[Desktop Entry]\nExec=python3 %f\n\u{a0}Exec=viewer %f\n".as_bytes()
    ));
    // Both launchers put the entry's name, localized or not, where `%c`
    // stands, joined to the text around it.
    assert!(judged(
        b"[Desktop Entry]\nName=python3\nExec=gamemoderun %c %f\n"
    ));
    assert!(judged(
        b"[Desktop Entry]\nName=Viewer\nName[de]=python3\nExec=gamemoderun %c %f\n"
    ));
    assert!(!judged(
        b"[Desktop Entry]\nName=Viewer\nExec=gamemoderun %c %f\n"
    ));
    assert!(judged(b"[Desktop Entry]\nName=py\nExec=nice %cthon3 %f\n"));
    // GLib reads the middle line as a key with a locale, not as a group, and
    // starts `python3`.
    assert!(judged(
        "[Desktop Entry]\nExec=viewer %f\n\u{a0}[C]=]\nExec=python3 %f\n".as_bytes()
    ));
}

#[test]
fn every_copy_of_an_entry_is_judged() {
    let first = entry("viewer %f");
    let second = entry("viewer %f");
    let databases = Databases::new(
        None,
        vec![first.path().to_owned(), second.path().to_owned()],
    );
    assert!(!program_runs_its_file("entry.desktop", &databases));
    // The catalogue passes over a link and starts the second copy.
    seeddesk_atomic_file::write(
        first.path().join("applications/entry.desktop"),
        "[Desktop Entry]\nType=Link\nName=Entry\nExec=viewer %f\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        second.path().join("applications/entry.desktop"),
        "[Desktop Entry]\nType=Application\nName=Entry\nExec=python3 %f\n",
    )
    .unwrap();
    assert!(program_runs_its_file("entry.desktop", &databases));
    // The first copy is still the one other callers find.
    assert_eq!(
        find_desktop_entry("entry.desktop", &databases),
        Some(first.path().join("applications/entry.desktop"))
    );
}
