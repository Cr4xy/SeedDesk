//! Printing through the real private-bus portal, broker and generation. The
//! lifecycle matrix uses a Rust scheduler peer. One real private CUPS/IPP
//! passthrough stack also checks the portal's accepted job through delivery.
//! GTK rendering, installed filters and printer discovery stay in the VM.

use super::bus_client::BusClient;
use super::generations::Bundle;
use super::print_scheduler::Scheduler;
use super::private_bus::{launch_terminal, PrivateBus};
use super::*;
use crate::dbus::{Message, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const PRINT: &str = "org.freedesktop.portal.Print";
const REQUEST: &str = "org.freedesktop.portal.Request";
const PDF: &[u8] = include_bytes!("../../../crates/seeddesk-printing/tests/document.pdf");
const CONSENT_DELAY: Duration = Duration::from_secs(1);
const TOKEN_LIFETIME: Duration = Duration::from_secs(120);

#[test]
fn the_exact_portal_response_names_the_real_scheduler_job_delivered_to_the_receiver() {
    seeddesk_test_seal::seal_test!();
    use super::printing_services::PrintingServices;
    use serde_json::json;

    let services = PrintingServices::start();
    services.publish_for_session();
    let mut printing = Printing::with_scheduler(services);
    let request = printing.prepare("real_scheduler");
    printing.approve();
    let prepared = printing.response(&request, 0);
    let token = prepared.entry("token").and_then(Value::as_i64).unwrap() as u32;
    let message = printing.document("real_document", token, "", true);
    let request = printing.request(message);
    let accepted = printing.response(&request, 0);
    let scheduler = accepted
        .entry("seeddesk-job-id")
        .and_then(Value::as_i64)
        .unwrap() as u32;
    assert!(scheduler > 0);
    let document = printing.scheduler.request(json!({"command": "document"}));
    let sink = document["sink_job"].as_u64().unwrap();
    assert_eq!(document["pages"], 1);
    assert_eq!(document["options"]["IPP_COPIES"], "2");
    assert_eq!(document["sha256"], crate::digest::hex(Sha256::digest(PDF)));
    let held = printing.scheduler.request(json!({"command": "inventory"}));
    assert_eq!(held["scheduler"].as_array().unwrap().len(), 1);
    assert_eq!(held["scheduler"][0]["job-id"], json!([scheduler]));
    assert_eq!(held["sink"][0]["job-id"], json!([sink]));
    assert_eq!(held["sink"][0]["job-state"], json!([5]));
    printing
        .scheduler
        .request(json!({"command": "finish", "job": sink, "outcome": "success"}));
    let completed = printing
        .scheduler
        .request(json!({"command": "completed", "scheduler": scheduler, "sink": sink}));
    assert_eq!(completed["scheduler"][0]["job-state"], json!([9]));
    assert_eq!(completed["sink"][0]["job-state"], json!([9]));
    assert_eq!(completed["callback_reaped"], true);
    printing.scheduler.stop();
}

fn dictionary(entries: Vec<(&str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: entries
            .into_iter()
            .map(|(name, value)| {
                Value::DictEntry(
                    Box::new(Value::Str(name.into())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            })
            .collect(),
    }
}

fn call(
    session: &mut HeadlessSession,
    client: &mut BusClient,
    message: Message,
) -> anyhow::Result<Message> {
    let serial = client.begin_call(message);
    let mut reply = None;
    session.wait_for("the printing portal to answer its method call", |_| {
        reply = client.poll_reply(serial);
        reply.is_some()
    });
    reply.unwrap()
}

struct Printing<S = Scheduler> {
    // Peers go before the session, so every activated service is reaped even
    // when an assertion fails while it is waiting for a person's answer.
    client: BusClient,
    bus: PrivateBus,
    scheduler: S,
    session: HeadlessSession,
}

impl Printing<Scheduler> {
    fn start() -> Self {
        Self::with_scheduler(Scheduler::start())
    }
}

impl<S> Printing<S> {
    fn with_scheduler(scheduler: S) -> Self {
        let mut session = HeadlessSession::start_with(
            HeadlessStart::default_display()
                .application(super::launches::StandIn::seedterm())
                .capture_logs(),
        );
        let launch = launch_terminal(&mut session);
        let bus = session.private_bus(&launch);
        let mut client = bus.client();
        client.subscribe(
            "type='signal',interface='org.freedesktop.portal.Request',member='Response'",
        );
        Self {
            client,
            bus,
            scheduler,
            session,
        }
    }

    fn prepare(&mut self, handle: &str) -> String {
        let message = Message::call(PORTAL, PATH, PRINT, "PreparePrint").with_body(vec![
            Value::Str(String::new()),
            Value::Str("Printing test document".into()),
            dictionary(vec![
                ("n-copies", Value::Str("2".into())),
                ("duplex", Value::Str("vertical".into())),
                ("use-color", Value::Str("true".into())),
            ]),
            dictionary(vec![]),
            dictionary(vec![("handle_token", Value::Str(handle.into()))]),
        ]);
        self.request(message)
    }

    fn document(&self, handle: &str, token: u32, parent: &str, valid: bool) -> Message {
        let path = self.session.directory().join("document.pdf");
        seeddesk_atomic_file::write(&path, PDF).unwrap();
        let document = File::open(if valid {
            path.as_path()
        } else {
            Path::new("/dev/zero")
        })
        .unwrap();
        let mut message = Message::call(PORTAL, PATH, PRINT, "Print");
        let descriptor = message.attach_unix_fd(document.into()).unwrap();
        message.with_body(vec![
            Value::Str(parent.into()),
            Value::Str("Printing test document".into()),
            descriptor,
            dictionary(vec![
                ("handle_token", Value::Str(handle.into())),
                ("token", Value::Uint32(token)),
            ]),
        ])
    }

    fn request(&mut self, message: Message) -> String {
        let reply =
            call(&mut self.session, &mut self.client, message).expect("admit the print request");
        reply.body[0]
            .as_str()
            .expect("the request object path")
            .into()
    }

    fn response(&mut self, path: &str, code: u32) -> Value {
        let mut answer = None;
        let client = &mut self.client;
        self.session
            .wait_for("the print worker's public completion", |_| {
                let mut messages = client.take_signals(|message| {
                    message.path.as_deref() == Some(path)
                        && message.member.as_deref() == Some("Response")
                });
                assert!(messages.len() <= 1, "a print request answered twice");
                answer = messages.pop();
                answer.is_some()
            });
        let answer = answer.unwrap();
        assert_eq!(answer.body[0], Value::Uint32(code), "{answer:?}");
        self.no_dialog();
        answer.body[1].clone()
    }

    fn inventory(&mut self) -> Inventory {
        self.session.inventory()
    }

    fn dialog(&mut self) -> WidgetInventoryNode {
        let mut dialog = None;
        self.session
            .wait_for("the real desktop's print consent dialog", |session| {
                let inventory = session.inventory();
                dialog = inventory
                    .all(|node| node.role == "dialog" && node.label == "Print document")
                    .first()
                    .map(|(_, node)| (*node).clone());
                dialog.is_some()
            });
        let dialog = dialog.unwrap();
        assert!(
            dialog.control_id.as_ref().is_some_and(|id| !id.is_empty()),
            "print consent has no independent lifetime identity"
        );
        assert!(
            self.inventory()
                .all(|node| node.role == "text" && node.label == "Document: Printing test document")
                .len()
                == 1
        );
        dialog
    }

    fn print_button(&mut self) -> WidgetInventoryNode {
        self.inventory()
            .one("the print button", |node| {
                node.role == "button" && node.label == "Print"
            })
            .1
            .clone()
    }

    fn approve(&mut self) {
        self.dialog();
        self.session.advance(CONSENT_DELAY);
        let button = self.print_button();
        assert!(
            button.interaction.enabled,
            "the clock did not release print consent"
        );
        self.session.click(centre(&button));
    }

    fn no_dialog(&mut self) {
        self.session
            .wait_for("the completed print dialog to retire", |session| {
                let inventory = session.inventory();
                inventory
                    .inventory
                    .sources
                    .iter()
                    .any(|source| source.window.is_none() && source.nodes_complete)
                    && inventory
                        .all(|node| node.role == "dialog" && node.label == "Print document")
                        .is_empty()
            });
    }

    fn refused_token(&mut self, handle: &str, token: u32) {
        let request = self.document(handle, token, "", true);
        let error = call(&mut self.session, &mut self.client, request)
            .expect_err("spent or expired print token was reused");
        assert!(
            format!("{error:#}").contains("preparation token"),
            "{error:#}"
        );
    }
}

#[test]
fn print_consent_and_prepared_options_survive_reload_and_submit_exactly_once() {
    seeddesk_test_seal::seal_test!();
    let mut printing = Printing::start();
    let request = printing.prepare("prepared");
    let first = printing.dialog();
    let button = printing.print_button();
    assert!(!button.interaction.enabled);
    printing.session.click(centre(&button));
    assert_eq!(
        printing.dialog().control_id,
        first.control_id,
        "an early click consumed consent"
    );
    assert!(printing.scheduler.jobs().is_empty());

    let candidate = printing.session.stage_generation(Bundle {
        desktop: "printing",
        applications: "printing",
    });
    let generation = printing.session.generation_process_id();
    assert_eq!(
        printing.session.activate_bundle(&candidate)["status"],
        "activated"
    );
    assert_ne!(printing.session.generation_process_id(), generation);
    assert_eq!(
        printing.dialog().control_id,
        first.control_id,
        "reload replaced pending print consent"
    );
    printing.approve();
    let prepared = printing.response(&request, 0);
    let token = prepared.entry("token").and_then(Value::as_i64).unwrap() as u32;
    assert!(token > 0);
    assert_eq!(prepared.entry("seeddesk-copies"), Some(&Value::Uint32(2)));
    assert_eq!(
        prepared
            .entry("settings")
            .unwrap()
            .entry("n-copies")
            .and_then(Value::as_str),
        Some("1")
    );
    assert!(
        printing.scheduler.jobs().is_empty(),
        "preparation printed a document"
    );

    let rejected = printing.session.stage_generation(Bundle {
        desktop: "printing-rejected",
        applications: "printing",
    });
    printing
        .session
        .damage_bundle(&rejected, "seeddesk-desktop");
    let generation = printing.session.generation_process_id();
    assert_eq!(
        printing.session.activate_bundle(&rejected)["status"],
        "rejected"
    );
    assert_eq!(printing.session.generation_process_id(), generation);
    let mut other = printing.bus.client();
    let stolen = printing.document("stolen", token, "", true);
    assert!(
        call(&mut printing.session, &mut other, stolen).is_err(),
        "another sender borrowed print consent"
    );
    let request = printing.document("submitted", token, "", true);
    let request = printing.request(request);
    let response = printing.response(&request, 0);
    assert_eq!(response.entry("seeddesk-job-id"), Some(&Value::Uint32(1)));
    printing.refused_token("replayed", token);
    let jobs = printing.scheduler.jobs();
    assert_eq!(
        jobs.len(),
        1,
        "one consent submitted more than one document"
    );
    assert_eq!(jobs[0].document, PDF);
    assert_eq!(jobs[0].attributes["copies"], 2_u32.to_be_bytes());
    assert_eq!(jobs[0].attributes["sides"], b"two-sided-long-edge");
    assert_eq!(jobs[0].attributes["media"], b"iso_a4_210x297mm");
    assert_eq!(jobs[0].attributes["print-color-mode"], b"color");
}

#[test]
fn print_refusal_cancellation_close_sender_loss_and_invalid_inputs_submit_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut printing = Printing::start();
    let request = printing.document("refused", 0, "", true);
    let request = printing.request(request);
    printing.dialog();
    printing.scheduler.refuse(true);
    printing.approve();
    printing.response(&request, 2);
    printing.scheduler.refuse(false);

    let request = printing.document("cancelled", 0, "", true);
    let request = printing.request(request);
    printing.dialog();
    printing.session.advance(CONSENT_DELAY);
    printing.session.tap(keys::ESCAPE);
    printing.response(&request, 1);

    let request = printing.document("closed", 0, "", true);
    let request = printing.request(request);
    printing.dialog();
    call(
        &mut printing.session,
        &mut printing.client,
        Message::call(PORTAL, &request, REQUEST, "Close"),
    )
    .expect("close the public print request");
    printing.no_dialog();
    // Positive retirement: the broker has answered/reaped every service call
    // before the no-submission oracle is read, rather than sleeping for it.
    printing
        .session
        .wait_for("all closed print-policy calls to retire", |session| {
            session.runtime.desktop_service_requests.is_empty()
        });

    let request = printing.document("abandoned", 0, "", true);
    printing.request(request);
    printing.dialog();
    let mut replacement = printing.bus.client();
    replacement
        .subscribe("type='signal',interface='org.freedesktop.portal.Request',member='Response'");
    drop(std::mem::replace(&mut printing.client, replacement));
    printing.no_dialog();
    printing
        .session
        .wait_for("all disconnected print-policy calls to retire", |session| {
            session.runtime.desktop_service_requests.is_empty()
        });

    for (handle, parent, valid) in [
        ("invalid_document", "", false),
        ("invalid_parent", "wayland:missing", true),
    ] {
        let request = printing.document(handle, 0, parent, valid);
        let request = printing.request(request);
        printing.response(&request, 2);
    }
    printing.session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        printing
            .session
            .runtime
            .wayland
            .desktop_appearance
            .scene_plane,
        ScenePlane::Exclusive
    );
    let request = printing.document("locked", 0, "", true);
    let request = printing.request(request);
    printing.response(&request, 1);
    assert!(
        printing.scheduler.jobs().is_empty(),
        "a refused, closed or unapproved request submitted a job"
    );
}

#[test]
fn print_without_preparation_requires_consent_and_preserves_the_document() {
    seeddesk_test_seal::seal_test!();
    let mut printing = Printing::start();
    let request = printing.document("direct", 0, "", true);
    let request = printing.request(request);
    printing.dialog();
    assert!(
        printing.scheduler.jobs().is_empty(),
        "a direct request printed before consent"
    );
    printing.approve();
    let response = printing.response(&request, 0);
    assert_eq!(response.entry("seeddesk-job-id"), Some(&Value::Uint32(1)));
    let jobs = printing.scheduler.jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].document, PDF);
}

#[test]
fn prepared_print_expires_on_the_controlled_clock_and_a_lost_reply_is_never_replayed() {
    seeddesk_test_seal::seal_test!();
    let mut printing = Printing::start();
    let request = printing.prepare("expires");
    printing.approve();
    let prepared = printing.response(&request, 0);
    let token = prepared.entry("token").and_then(Value::as_i64).unwrap() as u32;
    printing.session.advance(TOKEN_LIFETIME);
    printing.refused_token("expired", token);
    assert!(printing.scheduler.jobs().is_empty());

    let request = printing.prepare("uncertain");
    printing.approve();
    let prepared = printing.response(&request, 0);
    let token = prepared.entry("token").and_then(Value::as_i64).unwrap() as u32;
    printing.scheduler.lose_reply();
    let request = printing.document("lost_reply", token, "", true);
    let request = printing.request(request);
    let response = printing.response(&request, 2);
    assert!(response
        .entry("seeddesk-error")
        .and_then(Value::as_str)
        .unwrap()
        .contains("second copy"));
    printing.refused_token("uncertain_replayed", token);
    let jobs = printing.scheduler.jobs();
    assert_eq!(jobs.len(), 1, "an uncertain print was submitted again");
    assert_eq!(jobs[0].document, PDF);
}

#[test]
fn native_print_attention_admits_only_verified_current_jobs_and_replies_through_the_relay() {
    seeddesk_test_seal::seal_test!();
    let scheduler = Scheduler::start();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display().application(super::launches::StandIn::seedterm()),
    );
    let launch = launch_terminal(&mut session);
    let client =
        seeddesk_printing::Client::local_for_user(&session.runtime.application_session.user);
    let printer = client.printer("Fixture").unwrap();
    let register = |session: &mut HeadlessSession, id| {
        let body = serde_json::to_vec(&serde_json::json!({
            "service":"printing_attention", "version":1, "operation":"register",
            "destination":"Fixture", "id":id,
        }))
        .unwrap();
        let call = session.call_desktop_service_as(&launch, &body);
        // Ordinary events poll finite provider completions without inventing
        // elapsed time or racing a worker against an attention deadline.
        session.wait_for("the exact print lookup's service reply", |session| {
            session
                .runtime
                .dispatch_desktop_event(DesktopEvent::StateChanged);
            call.answered()
        });
        let reply: serde_json::Value = session.answer_json(&call);
        reply["registered"].as_bool().unwrap()
    };
    assert!(!register(&mut session, 999));
    assert_eq!(
        session.generation_state()["printing_attention"]["tracker"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let first = client
        .submit(&printer, &printer.defaults, PDF, &AtomicBool::new(false))
        .unwrap();
    let second = client
        .submit(&printer, &printer.defaults, PDF, &AtomicBool::new(false))
        .unwrap();
    let calls = [first, second].map(|id| {
        session.call_desktop_service_json(
            &launch,
            &serde_json::json!({
                "service":"printing_attention", "version":1, "operation":"register",
                "destination":"Fixture", "id":id,
            }),
        )
    });
    session.wait_for("both concurrent print registrations", |session| {
        session
            .runtime
            .dispatch_desktop_event(DesktopEvent::StateChanged);
        calls.iter().all(ServiceCall::answered)
    });
    for call in &calls {
        let reply: serde_json::Value = session.answer_json(call);
        assert_eq!(reply["registered"], true);
    }
    assert!(register(&mut session, first));
    assert_eq!(
        session.generation_state()["printing_attention"]["tracker"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let cancelled = client
        .submit(&printer, &printer.defaults, PDF, &AtomicBool::new(false))
        .unwrap();
    client.cancel("Fixture", cancelled).unwrap();
    assert!(!register(&mut session, cancelled));
    assert_eq!(
        session.generation_state()["printing_attention"]["tracker"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        scheduler.jobs().len(),
        3,
        "registration must never replay submission"
    );
    assert!(scheduler.jobs().iter().all(|job| job.document == PDF));
}
