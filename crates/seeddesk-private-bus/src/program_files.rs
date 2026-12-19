//! Opening a file whose usual program runs it, by its type — a Windows
//! program, a Java archive or an AppImage — or by that program: Wine, or a
//! runtime or interpreter handed the file as the program.
//!
//! Every ordinary open ends in this opener — a double click on the desktop or
//! in File Explorer, and the **Open** answer of File Explorer's Run question.
//! For such a file, opening it is starting it, so its usual program is never
//! started from here, not even one the person set as the default for the
//! type. The desktop's program chooser is asked instead, through the session
//! portal's `OpenFile` on this launch's own bus, which names the file by
//! descriptor and hands it to the program the person picks. That question
//! offers no Always.
//!
//! What the person picks is remembered for that one file
//! ([`seeddesk_desktop_applications::file_programs`]), and a later open of the
//! same file — the same path, and the same device, inode, size and
//! modification time — starts the program picked without asking again. A
//! moved, copied, replaced or edited file is asked about again, and so is one
//! whose remembered program is no longer installed.

use super::*;
use seeddesk_desktop_applications::file_programs::{self, FileIdentity};
use std::os::unix::fs::OpenOptionsExt;

const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const OPEN_URI_INTERFACE: &str = "org.freedesktop.portal.OpenURI";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
const REMEMBER_FILE_OPTION: &str = "seeddesk_remember_file";
const RESPONSE_OPENED: u32 = 0;
const RESPONSE_CANCELLED: u32 = 1;

pub(super) fn open(
    path: &Path,
    association: &ResourceAssociation,
    token: Option<&str>,
    startup_id: Option<&str>,
) -> Result<()> {
    let record = file_programs::record_path().ok();
    open_with(
        path,
        record.as_deref(),
        |program| open_remembered(association, program, token, startup_id),
        |file| ask(file, token),
    )
}

/// [`open`], with the record kept at `record`, the remembered program
/// started by `open_remembered` — which answers `false` when that program can
/// no longer be started — and the chooser asked by `ask`.
fn open_with(
    path: &Path,
    record: Option<&Path>,
    open_remembered: impl FnOnce(&str) -> Result<bool>,
    ask: impl FnOnce(fs::File) -> Result<()>,
) -> Result<()> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)
        .context("find the file to open")?;
    if let Some(program) = record.and_then(|record| remembered(record, &file)) {
        if open_remembered(&program)? {
            return Ok(());
        }
    }
    ask(file)
}

/// The program remembered for `file`, by the name its descriptor resolves to
/// and one `fstat` of it: the same name and identity the portal records.
fn remembered(record: &Path, file: &fs::File) -> Option<String> {
    // descriptor-path: in-process this process reads the name of the descriptor it opened
    let named = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
    let identity = FileIdentity::of(&file.metadata().ok()?)?;
    file_programs::remembered_in(record, &named, &identity)
}

/// Starts `program` with the file, the way any open starts the program its
/// type names. `false` when no such program is installed any more or the
/// desktop answers that the remembered SeedDesk app is unavailable.
fn open_remembered(
    association: &ResourceAssociation,
    program: &str,
    token: Option<&str>,
    startup_id: Option<&str>,
) -> Result<bool> {
    if let Some(application) = seeddesk_application_for(program) {
        let path = association
            .local_path
            .as_deref()
            .context("a remembered program opens a local file")?;
        return open_remembered_seeddesk_application(
            application,
            path,
            &association.mime_type,
            open_with_seeddesk_application_checked,
        );
    }
    let installed = valid_desktop_file_id(program) && find_desktop_entry(program).is_some();
    if !installed {
        return Ok(false);
    }
    let association = ResourceAssociation {
        mime_type: association.mime_type.clone(),
        uri: association.uri.clone(),
        local_path: association.local_path.clone(),
        default_id: program.to_owned(),
        runs_when_opened: false,
    };
    let resource = association
        .local_path
        .clone()
        .context("a remembered program opens a local file")?;
    open_association(&association, resource.as_os_str(), token, startup_id).map(|()| true)
}

fn open_remembered_seeddesk_application(
    application: &str,
    path: &Path,
    mime_type: &str,
    open_app: impl FnOnce(&str, &Path, &str) -> Result<SeedDeskOpenOutcome>,
) -> Result<bool> {
    match open_app(application, path, mime_type)? {
        SeedDeskOpenOutcome::Opened => Ok(true),
        SeedDeskOpenOutcome::Unavailable(_) => Ok(false),
    }
}

/// Asks the desktop's program chooser, through the portal on this launch's
/// own bus, and waits for the person's answer. Giving up in the chooser is
/// not a failure.
fn ask(file: fs::File, token: Option<&str>) -> Result<()> {
    let address = env::var(SESSION_BUS_ADDRESS_ENVIRONMENT)
        .context("the private session bus address is missing")?;
    let socket = unix_socket_from_bus_address(&address)?;
    // SAFETY: getuid always succeeds and reads no memory.
    let mut connection = Connection::open(&socket, unsafe { libc::getuid() })?;
    // Subscribed before the call, so an answer given at once is still seen.
    bus_call(
        &mut connection,
        "AddMatch",
        vec![Value::Str(format!(
            "type='signal',interface='{REQUEST_INTERFACE}',member='Response'"
        ))],
    )?;
    let handle_token = format!("seeddesk_open_{}", uuid::Uuid::new_v4().simple());
    let serial = connection.send(open_file_call(OwnedFd::from(file), token, &handle_token)?)?;
    // The bus starts the portal for this call, which can take a moment; the
    // bus itself answers if it cannot.
    let reply = connection.await_reply_however_long(serial)?;
    let [Value::ObjectPath(handle)] = reply.body.as_slice() else {
        bail!("the desktop portal gave no request for the question");
    };
    loop {
        for message in connection.receive()? {
            if message.kind == dbus::MessageKind::Signal
                && message.path.as_deref() == Some(handle.as_str())
                && message.is(REQUEST_INTERFACE, "Response")
            {
                return response_outcome(&message.body);
            }
        }
        if connection.is_closed() {
            bail!("the session bus closed before the question was answered");
        }
        connection.wait(None);
    }
}

/// The portal's `OpenFile` call for `file`, asking, carrying the launch's
/// activation proof so the program picked can take the foreground.
fn open_file_call(file: OwnedFd, token: Option<&str>, handle_token: &str) -> Result<Message> {
    let mut call = Message::call(PORTAL_SERVICE, PORTAL_PATH, OPEN_URI_INTERFACE, "OpenFile");
    let descriptor = call.attach_unix_fd(file)?;
    let option = |key: &str, value: Value| {
        Value::DictEntry(
            Box::new(Value::Str(key.to_owned())),
            Box::new(Value::Variant(Box::new(value))),
        )
    };
    let mut options = vec![
        option("handle_token", Value::Str(handle_token.to_owned())),
        option("ask", Value::Bool(true)),
        option(REMEMBER_FILE_OPTION, Value::Bool(true)),
    ];
    if let Some(token) = token {
        options.push(option("activation_token", Value::Str(token.to_owned())));
    }
    Ok(call.with_body(vec![
        Value::Str(String::new()),
        descriptor,
        Value::Array {
            element: "{sv}".to_owned(),
            items: options,
        },
    ]))
}

fn response_outcome(body: &[Value]) -> Result<()> {
    match body {
        [Value::Uint32(RESPONSE_OPENED | RESPONSE_CANCELLED), ..] => Ok(()),
        [Value::Uint32(_), results] => match results.entry("error").and_then(Value::as_str) {
            Some(reason) => bail!("{reason}"),
            None => bail!("The desktop could not open the file with the program chosen."),
        },
        _ => bail!("the desktop portal gave an answer this opener does not understand"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity_of(path: &Path) -> FileIdentity {
        FileIdentity::of(&fs::metadata(path).unwrap()).unwrap()
    }

    /// Desktop and File Explorer both route Windows executables through this opener: ask the
    /// chooser first, reuse the pick for the same file identity, and re-ask if replaced at the same
    /// path.
    #[test]
    fn a_windows_program_is_asked_about_then_opens_with_the_pick_until_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("file-programs.json");
        let setup = directory.path().join("setup.exe");
        seeddesk_atomic_file::write(&setup, b"MZ\x90\x00 first").unwrap();

        let asked = std::cell::Cell::new(0);
        let opened = std::cell::RefCell::new(Vec::new());
        let open_once = |installed: bool| {
            open_with(
                &setup,
                Some(&record),
                |program| {
                    opened.borrow_mut().push(program.to_owned());
                    Ok(installed)
                },
                |file| {
                    assert_eq!(
                        FileIdentity::of(&file.metadata().unwrap()),
                        Some(identity_of(&setup))
                    );
                    asked.set(asked.get() + 1);
                    Ok(())
                },
            )
            .unwrap();
        };

        open_once(true);
        assert_eq!(
            (asked.get(), opened.borrow().len()),
            (1, 0),
            "never started unasked"
        );

        let resolved = fs::canonicalize(&setup).unwrap();
        file_programs::remember_in(&record, &resolved, &identity_of(&setup), "wine.desktop")
            .unwrap();
        open_once(true);
        assert_eq!(asked.get(), 1, "the same file opens without a question");
        assert_eq!(opened.borrow().as_slice(), ["wine.desktop"]);

        // A remembered program that is gone is asked about again.
        open_once(false);
        assert_eq!(asked.get(), 2);

        seeddesk_atomic_file::write(&setup, b"MZ\x90\x00 second").unwrap();
        open_once(true);
        assert_eq!(asked.get(), 3);
        assert_eq!(opened.borrow().len(), 2);
    }

    #[test]
    fn the_question_names_the_file_by_descriptor_and_asks_for_this_file_alone() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("tool.jar");
        seeddesk_atomic_file::write(&file, b"PK").unwrap();
        let descriptor = OwnedFd::from(fs::File::open(&file).unwrap());
        let call = open_file_call(descriptor, Some("proof"), "seeddesk_open_1").unwrap();
        assert!(call.is(OPEN_URI_INTERFACE, "OpenFile"));
        assert_eq!(call.unix_fd_count(), 1);
        let [Value::Str(parent), Value::UnixFd(0), options] = call.body.as_slice() else {
            panic!("unexpected OpenFile body {:?}", call.body)
        };
        assert!(parent.is_empty());
        assert_eq!(options.signature(), "a{sv}");
        for (key, value) in [
            ("ask", Value::Bool(true)),
            (REMEMBER_FILE_OPTION, Value::Bool(true)),
            ("handle_token", Value::Str("seeddesk_open_1".into())),
            ("activation_token", Value::Str("proof".into())),
        ] {
            assert_eq!(options.entry(key), Some(&value), "{key}");
        }
    }

    #[test]
    fn a_cancelled_question_is_no_failure_and_a_refusal_says_why() {
        let results = |entries: Vec<Value>| Value::Array {
            element: "{sv}".into(),
            items: entries,
        };
        assert!(response_outcome(&[Value::Uint32(0), results(Vec::new())]).is_ok());
        assert!(response_outcome(&[Value::Uint32(1), results(Vec::new())]).is_ok());
        let refused = response_outcome(&[
            Value::Uint32(2),
            results(vec![Value::DictEntry(
                Box::new(Value::Str("error".into())),
                Box::new(Value::Variant(Box::new(Value::Str(
                    "Unlock the desktop before opening this resource.".into(),
                )))),
            )]),
        ])
        .unwrap_err();
        assert_eq!(
            refused.to_string(),
            "Unlock the desktop before opening this resource."
        );
        assert!(response_outcome(&[Value::Uint32(2), results(Vec::new())]).is_err());
        assert!(response_outcome(&[]).is_err());
    }

    #[test]
    fn an_unavailable_remembered_seeddesk_app_is_asked_about_again_while_a_call_error_fails() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("file-programs.json");
        let file = directory.path().join("tool.exe");
        seeddesk_atomic_file::write(&file, b"MZ\x90\x00").unwrap();
        let resolved = fs::canonicalize(&file).unwrap();
        file_programs::remember_in(
            &record,
            &resolved,
            &identity_of(&file),
            "seeddesk-viewer.photos.desktop",
        )
        .unwrap();

        let asked = std::cell::Cell::new(0);
        let seen = std::cell::RefCell::new(Vec::new());
        open_with(
            &file,
            Some(&record),
            |program| {
                let app = seeddesk_application_for(program).unwrap();
                seen.borrow_mut().push(app.to_owned());
                open_remembered_seeddesk_application(
                    app,
                    &file,
                    "application/x-ms-dos-executable",
                    |_, _, _| Ok(SeedDeskOpenOutcome::Unavailable("gone".to_owned())),
                )
            },
            |_| {
                asked.set(asked.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(seen.borrow().as_slice(), ["viewer.photos"]);
        assert_eq!(
            asked.get(),
            1,
            "an unavailable remembered SeedDesk app falls back to asking"
        );

        let transport_error = open_with(
            &file,
            Some(&record),
            |program| {
                let app = seeddesk_application_for(program).unwrap();
                open_remembered_seeddesk_application(
                    app,
                    &file,
                    "application/x-ms-dos-executable",
                    |_, _, _| Err(anyhow::anyhow!("ask the desktop: socket closed")),
                )
            },
            |_| {
                asked.set(asked.get() + 1);
                Ok(())
            },
        );
        assert!(transport_error.is_err());
        assert_eq!(
            asked.get(),
            1,
            "a failed desktop call is not treated as missing"
        );
    }
}
