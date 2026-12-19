//! Real, private CUPS and OpenPrinting receiver processes. This fixture proves
//! scheduler/IPP/document integration; installed authorization, advertisement,
//! toolkit rendering and scanout have separate witnesses.

use super::*;
use seeddesk_test_seal::process::{Birth, OwnedProcess, ProcessIdentity, ProcessSpec};
use serde_json::{json, Value as Json};
use std::io::{BufRead, BufReader};

pub(super) struct PrintingServices {
    // Custody is established before release and outlives every control socket.
    owner: OwnedProcess,
    stream: BufReader<UnixStream>,
    sequence: u64,
    descendants: Vec<ProcessIdentity>,
    pub(super) ready: Json,
    directory: tempfile::TempDir,
}

impl PrintingServices {
    pub(super) fn start() -> Self {
        seeddesk_test_seal::assert_sealed("real native printing services");
        let directory = tempfile::Builder::new()
            .prefix("sd-print-")
            .tempdir_in("/tmp")
            .unwrap();
        let script = directory.path().join("services.py");
        seeddesk_atomic_file::write(&script, include_bytes!("printing_services.py")).unwrap();
        let (stream, child) = UnixStream::pair().unwrap();
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        stream.set_write_timeout(Some(HANG_GUARD)).unwrap();
        let resolve = |candidates: &[&str], label| {
            crate::system_executables::resolve_system_executable_candidates(candidates, label)
                .unwrap()
        };
        let ipp_backend = resolve(
            &["/usr/lib/cups/backend/ipp", "/usr/libexec/cups/backend/ipp"],
            "private printing IPP backend",
        );
        let programs = json!({
            "cupsd": resolve(&["/usr/sbin/cupsd", "/usr/bin/cupsd"], "private printing scheduler"),
            "lpadmin": resolve(&["/usr/sbin/lpadmin", "/usr/bin/lpadmin"], "private printing administration"),
            "ippeveprinter": resolve(&["/usr/sbin/ippeveprinter", "/usr/bin/ippeveprinter"], "private IPP receiver"),
            "avahi": resolve(&["/usr/sbin/avahi-daemon", "/usr/bin/avahi-daemon"], "private printing discovery"),
            "cups_server_bin": ipp_backend.parent().unwrap().parent().unwrap(),
        });
        let spec = ProcessSpec::new("/usr/bin/python3", directory.path())
            .arg("-I")
            .arg("-B")
            .arg(script)
            .arg(directory.path().join("private"))
            .arg(HANG_GUARD.as_secs().to_string())
            .arg(programs.to_string())
            .stdin(child.try_clone().unwrap().into())
            .stdout(child.into());
        let owner = OwnedProcess::spawn_held(spec).unwrap();
        let mut services = Self {
            owner,
            stream: BufReader::new(stream),
            sequence: 0,
            descendants: Vec::new(),
            ready: Json::Null,
            directory,
        };
        services.owner.release().unwrap();
        services.ready = services.receive();
        services.descendants = services.ready["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|child| services.pin_birth(child))
            .collect();
        services
    }

    fn pin_birth(&self, value: &Json) -> ProcessIdentity {
        let inner = Birth {
            pid: value["pid"].as_u64().unwrap().try_into().unwrap(),
            start_ticks: value["start_ticks"].as_u64().unwrap(),
        };
        // Python reports its allocation's PID namespace. Authenticate it
        // while alive, before releasing callbacks or stopping the services.
        let identity = self.owner.pin_descendant(inner).unwrap();
        assert!(!identity.exited().unwrap(), "already retired: {inner:?}");
        identity
    }

    fn require_retired(&self) {
        for identity in &self.descendants {
            identity.wait_retired().unwrap();
            let birth = identity.birth();
            assert!(!birth.exists(), "a printing child survived: {birth:?}");
        }
    }

    fn receive(&mut self) -> Json {
        let mut line = String::new();
        let count = self.stream.read_line(&mut line).unwrap();
        assert!(
            count > 0 && count < 1024 * 1024,
            "printing receipt absent or oversized"
        );
        let receipt: Json = serde_json::from_str(&line).unwrap();
        assert_eq!(receipt["sequence"], self.sequence, "stale printing receipt");
        assert!(
            receipt.get("error").is_none(),
            "printing fixture failed: {receipt}"
        );
        receipt["result"].clone()
    }

    pub(super) fn request(&mut self, mut request: Json) -> Json {
        let document = request["command"] == "document";
        self.sequence += 1;
        request["sequence"] = self.sequence.into();
        writeln!(self.stream.get_mut(), "{request}").unwrap();
        self.stream.get_mut().flush().unwrap();
        let result = self.receive();
        if document {
            let identity = self.pin_birth(&result["birth"]);
            self.descendants.push(identity);
        }
        result
    }

    pub(super) fn client(&self) -> seeddesk_printing::Client {
        seeddesk_printing::Client::at(
            PathBuf::from(self.ready["socket"].as_str().unwrap()),
            self.ready["user"].as_str().unwrap().into(),
        )
    }

    pub(super) fn publish_for_session(&self) {
        seeddesk_test_seal::assert_sealed("the private scheduler's production socket");
        fs::create_dir_all("/run/cups").unwrap();
        std::os::unix::fs::symlink(
            self.ready["socket"].as_str().unwrap(),
            "/run/cups/cups.sock",
        )
        .unwrap();
    }

    pub(super) fn stop(mut self) -> Json {
        let receipt = self.request(json!({"command": "stop"}));
        let state = self.owner.finish().unwrap();
        assert_eq!(state.exit_code, Some(0), "{state:?}");
        assert!(state.complete && !state.cancelled, "{state:?}");
        assert_eq!(receipt["children_remaining"], 0);
        self.require_retired();
        receipt
    }
}

impl Drop for PrintingServices {
    fn drop(&mut self) {
        // The custodian cancels and reaps the entire tree if startup, a
        // document assertion, or ordinary EOF cleanup failed or stalled.
        let _ = self.stream.get_mut().shutdown(std::net::Shutdown::Write);
        if let Err(error) = self.owner.cancel() {
            eprintln!("printing fixture cancellation failed during cleanup: {error}");
        }
        if let Err(error) = self.owner.finish() {
            eprintln!("printing fixture retirement evidence failed during cleanup: {error}");
        }
    }
}

fn one_job(inventory: &Json, side: &str, id: u32) -> Json {
    let jobs = inventory[side].as_array().unwrap();
    assert_eq!(jobs.len(), 1, "{inventory}");
    assert_eq!(jobs[0]["job-id"], json!([id]));
    jobs[0].clone()
}

fn submit(services: &PrintingServices) -> u32 {
    let client = services.client();
    let printer = client
        .printer(services.ready["queue"].as_str().unwrap())
        .unwrap();
    assert!(printer.valid(), "{printer:?}");
    let mut options = printer.defaults.clone();
    options.copies = 2;
    options.sides = "two-sided-long-edge".into();
    options.media = "iso_a4_210x297mm".into();
    options.color = "color".into();
    client
        .submit(
            &printer,
            &options,
            include_bytes!("../../../crates/seeddesk-printing/tests/document.pdf"),
            &AtomicBool::new(false),
        )
        .unwrap()
}

#[test]
fn real_cups_holds_a_received_pdf_until_explicit_completion_and_reaps_its_services() {
    seeddesk_test_seal::seal_test!();
    let mut services = PrintingServices::start();
    assert!(services.client().jobs().unwrap().is_empty());
    let id = submit(&services);
    let document = services.request(json!({"command": "document"}));
    let sink = document["sink_job"].as_u64().unwrap() as u32;
    assert_eq!(
        document["pages"], 1,
        "two copies must not become two PDF pages"
    );
    assert_eq!(document["options"]["CONTENT_TYPE"], "application/pdf");
    assert_eq!(document["receiver"], services.ready["receiver"]);
    let held = services.request(json!({"command": "inventory"}));
    let scheduler = one_job(&held, "scheduler", id);
    assert_eq!(scheduler["copies"], json!([2]));
    assert_eq!(scheduler["sides"], json!(["two-sided-long-edge"]));
    assert_eq!(scheduler["media"], json!(["iso_a4_210x297mm"]));
    assert_eq!(one_job(&held, "sink", sink)["job-state"], json!([5]));
    let original = include_bytes!("../../../crates/seeddesk-printing/tests/document.pdf");
    let spool = services
        .directory
        .path()
        .join(format!("private/spool/d{id:05}-001"));
    assert_eq!(fs::read(spool).unwrap(), original);
    let received = fs::read(document["path"].as_str().unwrap()).unwrap();
    assert_eq!(received, original);
    assert_eq!(
        document["sha256"],
        crate::digest::hex(Sha256::digest(&received))
    );
    assert_eq!(document["options"]["IPP_COPIES"], "2");
    // A fresh observation crosses the actual receiver while its callback is
    // held; absence of completion follows the barrier, not elapsed time.
    let held_again = services.request(json!({"command": "inventory"}));
    assert_eq!(one_job(&held_again, "sink", sink)["job-state"], json!([5]));
    services.request(json!({"command": "finish", "job": sink, "outcome": "success"}));
    let done = services.request(json!({"command": "completed", "scheduler": id, "sink": sink}));
    assert_eq!(one_job(&done, "sink", sink)["job-state"], json!([9]));
    assert_eq!(one_job(&done, "scheduler", id)["job-state"], json!([9]));
    assert_eq!(done["callback_reaped"], true);
    let started = services.ready["children"].as_array().unwrap().clone();
    let retired = services.stop();
    for process in started {
        assert!(retired["reaped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|ended| ended["pid"] == process["pid"]
                && ended["start_ticks"] == process["start_ticks"]));
    }
}

#[test]
fn a_real_receiver_failure_is_terminal_and_does_not_resubmit_the_document() {
    seeddesk_test_seal::seal_test!();
    let mut services = PrintingServices::start();
    let id = submit(&services);
    let document = services.request(json!({"command": "document"}));
    let sink = document["sink_job"].as_u64().unwrap() as u32;
    services.request(json!({"command": "finish", "job": sink, "outcome": "failure"}));
    let done = services.request(json!({"command": "completed", "scheduler": id, "sink": sink}));
    assert_eq!(one_job(&done, "sink", sink)["job-state"], json!([8]));
    // CUPS reports either cancelled (7) or completed (9) depending on which observer sees receiver
    // failure first.
    let scheduler = one_job(&done, "scheduler", id);
    assert!(
        scheduler["job-state"] == json!([7]) || scheduler["job-state"] == json!([9]),
        "{done}"
    );
    assert_eq!(done["callback_reaped"], true);
    assert_eq!(services.client().jobs().unwrap().len(), 1);
    services.stop();
}

#[test]
fn real_lpoptions_persists_preferences_only_in_the_private_home() {
    seeddesk_test_seal::seal_test!();
    let services = PrintingServices::start();
    // Safe to mutate env: seal_test! runs this case in its own isolated executable.
    std::env::set_var("HOME", services.ready["home"].as_str().unwrap());
    std::env::set_var("CUPS_SERVER", services.ready["socket"].as_str().unwrap());
    std::env::set_var(
        "CUPS_SERVERROOT",
        services.directory.path().join("private/conf"),
    );
    std::env::set_var("USER", services.ready["user"].as_str().unwrap());
    let client = seeddesk_printing::Client::local();
    let printer = client
        .printer(services.ready["queue"].as_str().unwrap())
        .unwrap();
    let mut options = printer.defaults.clone();
    options.copies = 2;
    options.sides = "two-sided-long-edge".into();
    seeddesk_printing::set_preferences(&printer, &options, true).unwrap();
    let reread = client.printer(&printer.name).unwrap();
    assert_eq!(reread.defaults, options);
    assert_eq!(
        client.snapshot().unwrap().default,
        Some(printer.name.clone())
    );
    let saved = fs::read_to_string(
        Path::new(services.ready["home"].as_str().unwrap()).join(".cups/lpoptions"),
    )
    .unwrap();
    assert!(
        saved.contains(&format!("Default {} ", printer.name)),
        "{saved}"
    );
    services.stop();
}

#[test]
fn an_abrupt_printing_owner_exit_reaps_the_held_document_and_all_services() {
    seeddesk_test_seal::seal_test!();
    let mut services = PrintingServices::start();
    submit(&services);
    services.request(json!({"command": "document"}));
    assert_eq!(
        services.descendants.len(),
        services.ready["children"].as_array().unwrap().len() + 1,
        "the held document callback needs its own pinned identity"
    );
    services.sequence += 1;
    let request = json!({"command": "crash", "sequence": services.sequence});
    writeln!(services.stream.get_mut(), "{request}").unwrap();
    services.stream.get_mut().flush().unwrap();
    let final_state = services.owner.finish().unwrap();
    assert_eq!(final_state.exit_code, Some(71));
    assert!(final_state.complete, "{final_state:?}");
    services.require_retired();
}
