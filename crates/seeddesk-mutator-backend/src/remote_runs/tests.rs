use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;

use serde_json::{json, Value};

use super::*;
use crate::vm_bridge::{parse_tool_call, VmToolRequest, VM_TOOLS};

const CHAT: &str = "0000000000000000000000000000c0de";
const OTHER_CHAT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const RUN: &str = "42:py-tests";

fn stand_in_sdscheduler(
    socket: &Path,
    handler: impl Fn(&Value) -> Value + Send + 'static,
    count: usize,
) -> std::thread::JoinHandle<Vec<Value>> {
    let listener = UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..count {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let answer = handler(&request);
            seen.push(request);
            (&stream)
                .write_all(format!("{answer}\n").as_bytes())
                .unwrap();
        }
        seen
    })
}

struct Fixture {
    _temporary: tempfile::TempDir,
    gateway: Gateway,
}

impl Fixture {
    #[track_caller]
    fn answer_ok(&self, request: &Request) -> crate::vm_bridge::VmPortalReply {
        let reply = self.gateway.answer(request);
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        reply
    }

    fn fetched_path(&self, run: &str, name: &str) -> std::path::PathBuf {
        self.gateway
            .worktree
            .join(FETCH_DIRECTORY)
            .join(run)
            .join(name)
    }
}

fn worktree(chat_number: u32, chat: &str) -> String {
    format!("/tmp/worktrees/chat-{chat_number}-{chat}/SeedDesk")
}

fn log_reply(id: u64, job: &str, text: &str) -> Value {
    json!({
        "done": true,
        "id": id,
        "job": job,
        "text": text,
        "truncated": false,
        "available": true
    })
}

fn fixture() -> Fixture {
    let temporary = tempfile::tempdir().unwrap();
    let worktree = temporary.path().join("SeedDesk");
    fs::create_dir(&worktree).unwrap();
    let gateway = Gateway {
        socket: temporary.path().join("sdscheduler.sock"),
        chat: CHAT.to_owned(),
        worktree,
        directory: temporary.path().to_path_buf(),
    };
    Fixture {
        _temporary: temporary,
        gateway,
    }
}

#[test]
fn each_tool_parses_its_own_arguments_within_their_bounds() {
    assert_eq!(
        parse(LIST_TOOL, &json!({})).unwrap(),
        Request::List { run: None }
    );
    assert_eq!(
        parse(FETCH_TOOL, &json!({"run": RUN, "name": "vm/failure.png"})).unwrap(),
        Request::Fetch {
            run: RUN.to_owned(),
            name: "vm/failure.png".to_owned(),
        }
    );
    assert_eq!(
        parse(
            SEARCH_TOOL,
            &json!({"run": RUN, "pattern": "panicked", "ignore_case": true, "context": 2})
        )
        .unwrap(),
        Request::Search {
            run: RUN.to_owned(),
            name: None,
            pattern: Some("panicked".to_owned()),
            ignore_case: true,
            context: Some(2),
            max_lines: None,
            tail: None,
        }
    );
    assert_eq!(
        parse(INSPECT_TOOL, &json!({"run": RUN, "process_id": 4242})).unwrap(),
        Request::Inspect {
            run: RUN.to_owned(),
            process_id: Some(4242),
        }
    );
    assert_eq!(
        parse(
            ALLOWANCE_TOOL,
            &json!({"attempt": "a1b2", "allowance_bytes": 40_000_000, "reason": "the screenshots"})
        )
        .unwrap(),
        Request::RaiseAllowance {
            run: None,
            attempt: Some("a1b2".to_owned()),
            allowance_bytes: 40_000_000,
            reason: "the screenshots".to_owned(),
        }
    );
    for (tool, arguments) in [
        (LIST_TOOL, json!({"run": "../etc"})),
        (LIST_TOOL, json!({"run": "UPPERCASE"})),
        (LIST_TOOL, json!({"action": "fetch"})),
        (LIST_TOOL, json!({"requester": CHAT})),
        (FETCH_TOOL, json!({"run": RUN})),
        (FETCH_TOOL, json!({"run": RUN, "name": "../request.json"})),
        (FETCH_TOOL, json!({"run": RUN, "name": "/etc/passwd"})),
        (FETCH_TOOL, json!({"run": RUN, "name": "a//b"})),
        (SEARCH_TOOL, json!({"run": RUN})),
        (SEARCH_TOOL, json!({"run": RUN, "pattern": "a", "tail": 3})),
        (SEARCH_TOOL, json!({"run": RUN, "pattern": ""})),
        (SEARCH_TOOL, json!({"run": RUN, "tail": 501})),
        (INSPECT_TOOL, json!({})),
        (INSPECT_TOOL, json!({"run": "../etc"})),
        (INSPECT_TOOL, json!({"run": RUN, "process_id": 0})),
        (
            ALLOWANCE_TOOL,
            json!({"allowance_bytes": 20_000_000, "reason": "more"}),
        ),
        (
            ALLOWANCE_TOOL,
            json!({"run": RUN, "allowance_bytes": 100_000_001, "reason": "more"}),
        ),
        (
            ALLOWANCE_TOOL,
            json!({"run": RUN, "allowance_bytes": 9_999_999, "reason": "more"}),
        ),
    ] {
        assert!(
            parse(tool, &arguments).is_err(),
            "{tool} accepted {arguments}"
        );
    }
}

#[test]
fn the_catalog_offers_every_remote_run_tool_without_a_guest() {
    for name in TOOL_NAMES {
        let tool = VM_TOOLS
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the catalog"));
        let schema = (tool.schema)();
        assert_eq!(schema["additionalProperties"], json!(false), "{name}");
        assert!(tool.description.contains("Only this chat"), "{name}");
    }
    for (name, arguments) in [
        (SEARCH_TOOL, json!({"run": RUN, "tail": 20})),
        (INSPECT_TOOL, json!({"run": RUN})),
    ] {
        let request = parse_tool_call(name, &arguments).unwrap();
        assert_eq!(request.tool(), name);
        assert!(request.answers_without_a_guest());
        assert!(!request.triggers_screen_recording());
        assert!(matches!(request, VmToolRequest::RemoteRun { .. }));
    }
    for name in TOOL_NAMES {
        assert!(crate::ToolRoles::default().shows(name));
    }
}

#[test]
fn the_gateway_refuses_an_unchecked_request() {
    let gateway = crate::vm_controller::VmGateway::new();
    let request: VmToolRequest = serde_json::from_value(json!({
        "operation": "remote_run",
        "request": {"action": "fetch", "run": RUN, "name": "../../outside"},
    }))
    .unwrap();
    let reply = gateway.answer(&request);
    assert_eq!(reply.outcome, VmPortalOutcome::Refused);
    assert!(
        reply.summary.contains("bounded contract"),
        "{}",
        reply.summary
    );
    let request = parse_tool_call(LIST_TOOL, &json!({})).unwrap();
    assert_eq!(
        gateway.answer(&request).outcome,
        VmPortalOutcome::Unavailable
    );
}

#[test]
fn gateway_talks_sdscheduler_protocol_and_isolates_other_chats() {
    let fixture = fixture();
    let status_reply = json!({
        "done": true,
        "active": [
            {"id": 42, "worktree": worktree(14, CHAT), "chat_id": CHAT, "jobs": {"running": 1}},
            {"id": 99, "worktree": worktree(15, OTHER_CHAT), "chat_id": OTHER_CHAT, "jobs": {"running": 1}}
        ],
        "waiting": [],
        "runs": [
            {
                "request": 42,
                "job": "py-tests",
                "run": "r42",
                "runner": "builder",
                "seconds": 12.5,
                "cpu": 1.8,
                "ram": 104857600
            },
            {
                "request": 99,
                "job": "other-job",
                "run": "r99",
                "runner": "builder",
                "seconds": 5.0
            }
        ],
        "machines": []
    });
    let req42_reply = json!({
        "done": true,
        "id": 42,
        "jobs": [{
            "id": "py-tests",
            "state": "running",
            "runner": "builder",
            "log_bytes": 128,
            "log_mtime": 1700000000,
            "progress_unfinished": ["test_alpha"]
        }]
    });
    let log_reply = log_reply(42, "py-tests", "line one\nboom failure here\nline three\n");
    let why_reply = json!({"done": true, "reasons": []});
    // Expect: list (status+req42), list other chat (status+req42), search (status+req42+read-log), inspect (status+req42+why-waiting) = 10 RPCs.
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| match req.get("command").and_then(Value::as_str) {
            Some("status") if req.get("id").is_none() => status_reply.clone(),
            Some("status") if req.get("id").and_then(Value::as_u64) == Some(42) => {
                req42_reply.clone()
            }
            Some("read-log") => log_reply.clone(),
            Some("why-waiting") => why_reply.clone(),
            other => json!({"error": format!("unexpected command {other:?}")}),
        },
        10,
    );

    let listed = fixture.answer_ok(&Request::List { run: None });
    assert_eq!(listed.data["runs"].as_array().unwrap().len(), 1);
    assert_eq!(listed.data["runs"][0]["run"], "42:py-tests");
    assert_eq!(listed.data["runs"][0]["server"], "builder");

    let other = fixture.gateway.answer(&Request::List {
        run: Some("99:other-job".to_owned()),
    });
    assert_eq!(other.outcome, VmPortalOutcome::Refused);

    let searched =
        fixture.answer_ok(&parse(SEARCH_TOOL, &json!({"run": RUN, "pattern": "boom"})).unwrap());
    assert_eq!(searched.data["matched"], 1);
    assert_eq!(searched.data["lines"], json!([[2, "boom failure here"]]));

    let inspected = fixture.answer_ok(&Request::Inspect {
        run: RUN.to_owned(),
        process_id: None,
    });
    assert_eq!(inspected.data["server"], "builder");
    assert_eq!(inspected.data["log_bytes"], 128);

    let requests = server.join().unwrap();
    assert!(requests.iter().all(|r| r.get("command").is_some()));
}

#[test]
fn fetch_writes_output_log_below_worktree_without_dirtying_git() {
    let fixture = fixture();
    let status_reply = json!({
        "done": true,
        "active": [{"id": 42, "worktree": worktree(14, CHAT), "chat_id": CHAT, "jobs": {"running": 1}}],
        "waiting": [],
        "runs": [],
        "machines": []
    });
    let req42_reply = json!({
        "done": true,
        "id": 42,
        "chat_id": CHAT,
        "jobs": [{"id": "py-tests", "state": "failed", "runner": "builder", "log_bytes": 11}]
    });
    let log_reply = log_reply(42, "py-tests", "hello world");
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| match req.get("command").and_then(Value::as_str) {
            Some("status") if req.get("id").is_none() => status_reply.clone(),
            Some("status") => req42_reply.clone(),
            Some("read-log") => log_reply.clone(),
            _ => json!({"error": "unexpected"}),
        },
        3,
    );
    fixture.answer_ok(&Request::Fetch {
        run: RUN.to_owned(),
        name: "output.log".to_owned(),
    });
    assert_eq!(
        fs::read_to_string(fixture.fetched_path(RUN, "output.log")).unwrap(),
        "hello world"
    );
    server.join().unwrap();
}

#[test]
fn ended_runs_priority_ordering_run_id_and_vm_artifact_fetch() {
    let fixture = fixture();
    // 36 passed jobs + failed "zz-clippy" (>32 limit): failed job must rank first (not truncated by
    // `take(32)`), resolve by opaque `run_id`, and fetch nested VM artifacts via `job`/`dest` even
    // after `output.log` exists.
    let mut jobs = (0..36)
        .map(|i| {
            json!({
                "id": format!("aa-passed-{i:02}"),
                "state": "passed",
                "runner": "buildhost"
            })
        })
        .collect::<Vec<_>>();
    jobs.push(json!({
        "id": "zz-clippy",
        "state": "failed",
        "runner": "buildhost",
        "run_id": "2066980479-1",
        "log_tail": "error[E0425]: cannot find type PathBuf\n",
        "vm_artifacts": "/remote/failed-vm-artifacts/zz-clippy",
        "vm_artifact_files": ["vm/failure.png", "journal.txt"]
    }));
    let status_reply = json!({
        "done": true,
        "features": ["read_log", "recent_requests"],
        "active": [],
        "waiting": [],
        "runs": [],
        "machines": []
    });
    let recent_reply = json!({
        "done": true,
        "requests": [
            {"id": 749, "state": "failed", "worktree": worktree(15, CHAT), "chat_id": CHAT},
            {"id": 750, "state": "failed", "worktree": worktree(99, OTHER_CHAT), "chat_id": OTHER_CHAT}
        ]
    });
    let req749_reply = json!({
        "done": true,
        "id": 749,
        "worktree": worktree(15, CHAT),
        "chat_id": CHAT,
        "jobs": jobs
    });
    let req750_reply = json!({
        "done": true,
        "id": 750,
        "worktree": worktree(99, OTHER_CHAT),
        "chat_id": OTHER_CHAT,
        "jobs": [{"id": "secret-job", "state": "failed", "runner": "buildhost"}]
    });
    let log_reply = log_reply(
        749,
        "zz-clippy",
        "compiling...\nerror[E0425]: cannot find type PathBuf\n",
    );
    // 25 RPCs total (3+3+4+4+4+3+4): step 6 skips `fetch-artifacts` because the fetched bundle is
    // already non-empty, and step 7 checks cross-chat denial.
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| match req.get("command").and_then(Value::as_str) {
            Some("status") if req.get("id").is_none() => status_reply.clone(),
            Some("recent-requests") => recent_reply.clone(),
            Some("status") if req.get("id").and_then(Value::as_u64) == Some(749) => {
                req749_reply.clone()
            }
            Some("status") if req.get("id").and_then(Value::as_u64) == Some(750) => {
                req750_reply.clone()
            }
            Some("read-log") => log_reply.clone(),
            Some("fetch-artifacts") => {
                assert_eq!(req.get("id").and_then(Value::as_u64), Some(749));
                assert_eq!(req.get("job").and_then(Value::as_str), Some("zz-clippy"));
                assert_eq!(
                    req.get("max_bytes").and_then(Value::as_u64),
                    Some(1_073_741_824)
                );
                let dest = Path::new(req.get("dest").and_then(Value::as_str).unwrap());
                assert!(!dest.exists(), "fetch-artifacts dest must not pre-exist");
                fs::create_dir_all(dest.join("vm")).unwrap();
                seeddesk_atomic_file::write(dest.join("vm/failure.png"), b"PNGDATA").unwrap();
                json!({"done": true, "id": 749, "job": "zz-clippy", "path": dest,
                       "files": 1, "omitted_files": 0, "omitted": []})
            }
            other => json!({"error": format!("unexpected {other:?}")}),
        },
        25,
    );

    let listed = fixture.answer_ok(&Request::List { run: None });
    let list_runs = listed.data["runs"].as_array().unwrap();
    assert_eq!(list_runs.len(), 32);
    assert_eq!(list_runs[0]["run"], "749:zz-clippy");
    assert_eq!(list_runs[0]["state"], "failed");

    let one = fixture.answer_ok(&Request::List {
        run: Some("2066980479-1".to_owned()),
    });
    let artifacts = one.data["artifacts"].as_array().unwrap();
    assert!(artifacts.iter().any(|a| a["name"] == "vm/failure.png"));
    assert!(artifacts.iter().any(|a| a["name"] == "journal.txt"));

    let searched = fixture.answer_ok(
        &parse(
            SEARCH_TOOL,
            &json!({"run": "749:zz-clippy", "pattern": "PathBuf"}),
        )
        .unwrap(),
    );
    assert_eq!(searched.data["matched"], 1);

    // 4. Pre-existing 0-byte output.log is NOT frozen behind already_fetched: it refreshes cleanly!
    let zero_log = fixture.fetched_path("749:zz-clippy", "output.log");
    fs::create_dir_all(zero_log.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&zero_log, b"").unwrap();
    let fetched_log = fixture.answer_ok(&Request::Fetch {
        run: "749:zz-clippy".to_owned(),
        name: "output.log".to_owned(),
    });
    assert!(fetched_log.data.get("already_fetched").is_none());
    assert!(fs::read_to_string(&zero_log).unwrap().contains("PathBuf"));

    // 5. Fetching nested VM artifact succeeds even though output.log already exists in run_dir; the answer names
    //    SDScheduler's own copy in the bundle.
    let fetched = fixture.answer_ok(&Request::Fetch {
        run: "749:zz-clippy".to_owned(),
        name: "vm/failure.png".to_owned(),
    });
    let path = fetched.data["path"].as_str().unwrap();
    assert!(path.ends_with(".artifacts-bundle/vm/failure.png"), "{path}");
    assert_eq!(fs::read(path).unwrap(), b"PNGDATA");
    assert_eq!(fetched.data["size_bytes"], 7);

    let missing = fixture.gateway.answer(&Request::Fetch {
        run: "749:zz-clippy".to_owned(),
        name: "journal.txt".to_owned(),
    });
    assert_eq!(missing.outcome, VmPortalOutcome::Refused);
    assert!(
        missing
            .summary
            .contains("journal.txt is not among the files fetched for")
            && missing.summary.contains("out of this chat's reach")
            && missing.summary.contains("on buildhost until pruned"),
        "{}",
        missing.summary
    );

    let other_chat_ended = fixture.gateway.answer(&Request::List {
        run: Some("750:secret-job".to_owned()),
    });
    assert_eq!(other_chat_ended.outcome, VmPortalOutcome::Refused);

    server.join().unwrap();
}

#[test]
fn fetch_never_writes_output_log_through_a_link() {
    let fixture = fixture();
    let status_reply = json!({
        "done": true,
        "active": [{"id": 42, "worktree": worktree(14, CHAT), "chat_id": CHAT, "jobs": {"running": 1}}],
        "waiting": [],
        "runs": [],
        "machines": []
    });
    let req42_reply = json!({
        "done": true,
        "id": 42,
        "jobs": [{"id": "py-tests", "state": "failed", "runner": "builder", "log_bytes": 11}]
    });
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| match req.get("command").and_then(Value::as_str) {
            Some("status") if req.get("id").is_none() => status_reply.clone(),
            Some("status") => req42_reply.clone(),
            _ => json!({"error": "unexpected"}),
        },
        4,
    );
    let outside = fixture.gateway.directory.join("outside");
    fs::create_dir(&outside).unwrap();
    let target = outside.join("target");
    seeddesk_atomic_file::write(&target, "kept").unwrap();
    let log = fixture.fetched_path(RUN, "output.log");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &log).unwrap();
    let fetch = Request::Fetch {
        run: RUN.to_owned(),
        name: "output.log".to_owned(),
    };
    let reply = fixture.gateway.answer(&fetch);
    assert_ne!(reply.outcome, VmPortalOutcome::Ok);
    assert!(reply.summary.contains("is in the way"), "{}", reply.summary);
    assert_eq!(fs::read_to_string(&target).unwrap(), "kept");

    let artifacts = fixture.gateway.worktree.join(".artifacts");
    fs::remove_dir_all(&artifacts).unwrap();
    std::os::unix::fs::symlink(&outside, &artifacts).unwrap();
    let reply = fixture.gateway.answer(&fetch);
    assert_ne!(reply.outcome, VmPortalOutcome::Ok);
    assert!(
        reply
            .summary
            .contains(&format!("{} is in the way", artifacts.display())),
        "{}",
        reply.summary
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    server.join().unwrap();
}

fn ended_failed_run_replies(req: &Value) -> Option<Value> {
    match req.get("command").and_then(Value::as_str) {
        Some("status") if req.get("id").is_none() => Some(json!({
            "done": true,
            "features": ["read_log", "recent_requests"],
            "active": [],
            "waiting": [],
            "runs": [],
            "machines": []
        })),
        Some("recent-requests") => Some(json!({
            "done": true,
            "requests": [{"id": 749, "state": "failed", "worktree": worktree(15, CHAT), "chat_id": CHAT}]
        })),
        Some("status") if req.get("id").and_then(Value::as_u64) == Some(749) => Some(json!({
            "done": true,
            "id": 749,
            "worktree": worktree(15, CHAT),
            "chat_id": CHAT,
            "jobs": [{
                "id": "zz-vm",
                "state": "failed",
                "runner": "buildhost",
                "run_id": "2066980479-1",
                "vm_artifacts": "/remote/failed-vm-artifacts/vm-20261209-014500-2066980479-1",
                "vm_artifact_files": ["vm/failure.png"]
            }]
        })),
        _ => None,
    }
}

#[test]
fn a_pruned_kept_folder_is_said_and_asked_for_again() {
    let fixture = fixture();
    // Each fetch: status, recent-requests, status(749), fetch-artifacts = 4; twice = 8.
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| {
            if let Some(reply) = ended_failed_run_replies(req) {
                return reply;
            }
            match req.get("command").and_then(Value::as_str) {
                Some("fetch-artifacts") => {
                    let dest = Path::new(req.get("dest").and_then(Value::as_str).unwrap());
                    fs::create_dir_all(dest).unwrap();
                    json!({"done": true, "files": 0, "omitted_files": 0, "path": dest})
                }
                other => json!({"error": format!("unexpected {other:?}")}),
            }
        },
        8,
    );
    for _ in 0..2 {
        let reply = fixture.gateway.answer(&Request::Fetch {
            run: "749:zz-vm".to_owned(),
            name: "vm/failure.png".to_owned(),
        });
        assert_eq!(reply.outcome, VmPortalOutcome::Refused);
        assert!(
            reply
                .summary
                .contains("were already pruned on buildhost; nothing is left to fetch."),
            "{}",
            reply.summary
        );
    }
    let seen = server.join().unwrap();
    assert_eq!(
        seen.iter()
            .filter(|req| req["command"] == "fetch-artifacts")
            .count(),
        2
    );
}

#[test]
fn a_link_planted_in_the_run_folder_is_never_followed() {
    let fixture = fixture();
    let outside = fixture.gateway.directory.join("outside");
    fs::create_dir_all(outside.join("vm")).unwrap();
    seeddesk_atomic_file::write(outside.join("vm/failure.png"), b"SECRET").unwrap();
    // Each fetch stops at the link: status, recent-requests, status(749) = 3; two cases = 6.
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| {
            ended_failed_run_replies(req)
                .unwrap_or_else(|| json!({"error": format!("unexpected {:?}", req["command"])}))
        },
        6,
    );
    let run = fixture.fetched_path("749:zz-vm", "");
    let fetch = || {
        fixture.gateway.answer(&Request::Fetch {
            run: "749:zz-vm".to_owned(),
            name: "vm/failure.png".to_owned(),
        })
    };
    let refused_in_the_way = |reply: &crate::vm_bridge::VmPortalReply| {
        assert_ne!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert!(
            reply.summary.contains("is in the way: remove it"),
            "{}",
            reply.summary
        );
        assert!(
            !reply.summary.contains("not among the files"),
            "{}",
            reply.summary
        );
        assert!(reply.data.get("size_bytes").is_none());
    };

    fs::create_dir_all(&run).unwrap();
    std::os::unix::fs::symlink(&outside, run.join(".artifacts-bundle")).unwrap();
    refused_in_the_way(&fetch());

    fs::remove_file(run.join(".artifacts-bundle")).unwrap();
    fs::create_dir(run.join(".artifacts-bundle")).unwrap();
    std::os::unix::fs::symlink(outside.join("vm"), run.join(".artifacts-bundle/vm")).unwrap();
    refused_in_the_way(&fetch());

    assert_eq!(fs::read(outside.join("vm/failure.png")).unwrap(), b"SECRET");
    let seen = server.join().unwrap();
    assert!(seen.iter().all(|req| req["command"] != "fetch-artifacts"));
}

#[test]
fn search_and_fetch_page_the_complete_log_when_read_log_range_is_supported() {
    let fixture = fixture();
    // Build a >600 KiB log so the early needle lies well before the trailing 512 KiB window.
    let mut full_log = String::from(
        "line 1 header\nEARLY-PANIC-NEEDLE: hung waiting for keeper\nline 3 after needle\n",
    );
    let pad = "x".repeat(70);
    for i in 0..8000 {
        use std::fmt::Write as _;
        writeln!(full_log, "noise line {i:05} {pad}").unwrap();
    }
    full_log
        .push_str("error: could not parse/generate dep info\n\nCaused by:\n  final cause line\n");
    assert!(full_log.len() > MAX_LOG_READ_BYTES as usize);

    let status_reply = json!({
        "done": true,
        "features": ["read_log", "read_log_range"],
        "active": [{"id": 42, "worktree": worktree(14, CHAT), "chat_id": CHAT, "jobs": {"running": 0}}],
        "waiting": [],
        "runs": [],
        "machines": []
    });
    let req42_reply = json!({
        "done": true,
        "id": 42,
        "jobs": [{
            "id": "py-tests",
            "state": "failed",
            "runner": "builder",
            "log_bytes": full_log.len()
        }]
    });
    let log_for_server = full_log.clone();
    // 1. search_remote_log across 2 windows: status, status(42), read-log(offset=0), read-log(offset=w1) = 4
    // 2. fetch_remote_artifact("output.log") across 2 windows: status, status(42), read-log(offset=0), read-log(offset=w1) = 4
    // Total = 8 RPCs.
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| match req.get("command").and_then(Value::as_str) {
            Some("status") if req.get("id").is_none() => status_reply.clone(),
            Some("status") => req42_reply.clone(),
            Some("read-log") => {
                let offset = req.get("offset").and_then(Value::as_u64).unwrap() as usize;
                let max_bytes = req
                    .get("max_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(MAX_LOG_READ_BYTES) as usize;
                let size = log_for_server.len();
                let start = offset.min(size);
                let end = (start + max_bytes).min(size);
                let mut slice = &log_for_server.as_bytes()[start..end];
                if let Some(nl) = (end < size)
                    .then(|| slice.iter().rposition(|b| *b == b'\n'))
                    .flatten()
                {
                    slice = &slice[..=nl];
                }
                let text = std::str::from_utf8(slice).unwrap();
                json!({
                    "done": true,
                    "id": 42,
                    "job": "py-tests",
                    "available": true,
                    "offset": start,
                    "next_offset": start + slice.len(),
                    "size": size,
                    "text": text
                })
            }
            other => json!({"error": format!("unexpected {other:?}")}),
        },
        8,
    );

    let searched = fixture.answer_ok(
        &parse(
            SEARCH_TOOL,
            &json!({"run": RUN, "pattern": "EARLY-PANIC-NEEDLE", "context": 1}),
        )
        .unwrap(),
    );
    assert_eq!(searched.data["matched"], 1);
    assert_eq!(searched.data["complete_log"], true);
    assert_eq!(searched.data["truncated"], false);
    assert_eq!(
        searched.data["lines"],
        json!([
            [1, "line 1 header"],
            [2, "EARLY-PANIC-NEEDLE: hung waiting for keeper"],
            [3, "line 3 after needle"]
        ])
    );

    let fetched = fixture.answer_ok(&Request::Fetch {
        run: RUN.to_owned(),
        name: "output.log".to_owned(),
    });
    assert_eq!(fetched.data["complete"], true);
    assert_eq!(fetched.data["truncated"], false);
    assert_eq!(fetched.data["size_bytes"], full_log.len() as u64);
    assert_eq!(
        fs::read_to_string(fixture.fetched_path(RUN, "output.log")).unwrap(),
        full_log
    );

    let seen = server.join().unwrap();
    let range_calls: Vec<&Value> = seen
        .iter()
        .filter(|req| req["command"] == "read-log" && req.get("offset").is_some())
        .collect();
    assert_eq!(range_calls.len(), 4);
    assert_eq!(range_calls[0]["offset"], 0);
    assert!(range_calls[1]["offset"].as_u64().unwrap() > 0);
}

#[test]
fn search_and_fetch_fall_back_honestly_when_complete_log_is_unavailable() {
    let fixture = fixture();
    let status_reply = json!({
        "done": true,
        "features": ["read_log", "read_log_range"],
        "active": [{"id": 42, "worktree": worktree(14, CHAT), "chat_id": CHAT, "jobs": {"running": 0}}],
        "waiting": [],
        "runs": [],
        "machines": []
    });
    let req42_reply = json!({
        "done": true,
        "id": 42,
        "jobs": [{"id": "py-tests", "state": "failed", "runner": "builder"}]
    });
    // 1. search: status, status(42), read-log(offset=0 -> unavailable), read-log(tail -> truncated) = 4
    // 2. fetch: status, status(42), read-log(offset=0 -> unavailable), read-log(tail -> truncated) = 4
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| match req.get("command").and_then(Value::as_str) {
            Some("status") if req.get("id").is_none() => status_reply.clone(),
            Some("status") => req42_reply.clone(),
            Some("read-log") if req.get("offset").is_some() => json!({
                "done": true,
                "id": 42,
                "job": "py-tests",
                "available": false,
                "text": "",
                "unavailable_reason": "the complete job log has been pruned"
            }),
            Some("read-log") => json!({
                "done": true,
                "id": 42,
                "job": "py-tests",
                "available": true,
                "truncated": true,
                "text": "only tail line\n"
            }),
            other => json!({"error": format!("unexpected {other:?}")}),
        },
        8,
    );

    let searched =
        fixture.answer_ok(&parse(SEARCH_TOOL, &json!({"run": RUN, "pattern": "missing"})).unwrap());
    assert_eq!(searched.data["matched"], 0);
    assert_eq!(searched.data["complete_log"], false);
    assert_eq!(searched.data["truncated"], true);
    assert!(
        searched
            .summary
            .contains("Only part of the log was searched."),
        "{}",
        searched.summary
    );

    let fetched = fixture.answer_ok(&Request::Fetch {
        run: RUN.to_owned(),
        name: "output.log".to_owned(),
    });
    assert_eq!(fetched.data["complete"], false);
    assert_eq!(fetched.data["truncated"], true);
    assert!(
        fetched.summary.contains("Fetched a truncated log to"),
        "{}",
        fetched.summary
    );
    assert_eq!(
        fs::read_to_string(fixture.fetched_path(RUN, "output.log")).unwrap(),
        "only tail line\n"
    );

    server.join().unwrap();
}

#[test]
fn gateway_ignores_requests_that_name_only_the_chat_folder() {
    let fixture = fixture();
    let status_reply = json!({
        "done": true,
        "features": ["read_log", "recent_requests"],
        "active": [
            {"id": 42, "worktree": worktree(14, CHAT), "jobs": {"running": 1}},
            {"id": 43, "worktree": worktree(14, CHAT), "chat_id": OTHER_CHAT, "jobs": {"running": 1}}
        ],
        "waiting": [],
        "runs": [],
        "machines": []
    });
    let recent_reply = json!({
        "done": true,
        "requests": [
            {"id": 700, "state": "failed", "worktree": worktree(14, CHAT)},
            {"id": 701, "state": "failed", "worktree": worktree(14, CHAT), "chat_id": OTHER_CHAT}
        ]
    });
    let req700_reply = json!({
        "done": true,
        "id": 700,
        "worktree": worktree(14, CHAT),
        "jobs": [{"id": "spoofed-job", "state": "failed", "runner": "builder"}]
    });
    let req701_reply = json!({
        "done": true,
        "id": 701,
        "worktree": worktree(14, CHAT),
        "chat_id": OTHER_CHAT,
        "jobs": [{"id": "other-job", "state": "failed", "runner": "builder"}]
    });
    // RPCs:
    // 1. list_runs: status, recent-requests = 2
    // 2. list_one("700:spoofed-job"): status, recent-requests, status(700) = 3
    // 3. list_one("701:other-job"): status, recent-requests, status(701) = 3
    let server = stand_in_sdscheduler(
        &fixture.gateway.socket,
        move |req| match req.get("command").and_then(Value::as_str) {
            Some("status") if req.get("id").is_none() => status_reply.clone(),
            Some("recent-requests") => {
                assert_eq!(req.get("chat_id").and_then(Value::as_str), Some(CHAT));
                assert!(req.get("worktree_contains").is_none());
                recent_reply.clone()
            }
            Some("status") if req.get("id").and_then(Value::as_u64) == Some(700) => {
                req700_reply.clone()
            }
            Some("status") if req.get("id").and_then(Value::as_u64) == Some(701) => {
                req701_reply.clone()
            }
            other => json!({"error": format!("unexpected {other:?}")}),
        },
        8,
    );

    let listed = fixture.answer_ok(&Request::List { run: None });
    assert!(listed.data["runs"].as_array().unwrap().is_empty());

    let ended_no_chat = fixture.gateway.answer(&Request::List {
        run: Some("700:spoofed-job".to_owned()),
    });
    assert_eq!(ended_no_chat.outcome, VmPortalOutcome::Refused);

    let ended_other_chat = fixture.gateway.answer(&Request::List {
        run: Some("701:other-job".to_owned()),
    });
    assert_eq!(ended_other_chat.outcome, VmPortalOutcome::Refused);

    server.join().unwrap();
}
