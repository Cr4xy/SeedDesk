//! Two chat brokers, each in its own gate sandbox, sharing one cold scan slot.
use super::ProgressEvidence;
use crate::gate::{
    tests::{
        assert_broker_success, commit_repo_file, install_fake_gate_script, spawn_broker_client,
        write_repo_file,
    },
    AuthenticatedBuildRequest, BuildRequestKind, ChatBuildBroker, GateInspectionRequest,
    GateInspector,
};
use crate::tests_prelude::*;

// The fixture replaces the rule evaluation with a controlled worker. Use
// each checkout's distinct input for its miss, and the real Python lock,
// fork, gate identities, namespaces and cache mounts.
const SCAN: &str = r#"import hashlib, os
from pathlib import Path
from tree_check_memo import KeptPasses, Key

tree = Path("README.md").read_bytes()
store = KeptPasses(Path(os.environ["SEEDDESK_TREE_CHECK_CACHE"]), by="a chat's gate")
key = Key({}, hashlib.sha256(tree).hexdigest())
assert not store.passed(key)
print("cache miss", flush=True)
with store.scan_slot():
    assert not store.passed(key)
    if tree == b"first":
        worker = os.fork()
        if not worker:
            Path("target").mkdir(exist_ok=True)
            os.mkfifo("target/scan")
            control = os.open("target/scan", os.O_RDWR)
            print("worker ready", flush=True)
            while (command := os.read(control, 1)) != b"q":
                print("worker read", command.decode(), flush=True)
            os._exit(0)
        assert os.waitpid(worker, 0)[1] == 0
    print("scan complete", flush=True)
"#;

type GateResult = (i32, Vec<u8>, Vec<u8>);

struct Scan {
    inspector: Arc<GateInspector>,
    client: Option<thread::JoinHandle<GateResult>>,
    _broker: ChatBuildBroker,
}

impl Scan {
    fn start(workspace: &ChatWorkspace, number: u64) -> Self {
        let broker = ChatBuildBroker::start(workspace, number).unwrap();
        let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
        let client = spawn_broker_client(
            &broker,
            AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance),
        );
        Self {
            inspector,
            client: Some(client),
            _broker: broker,
        }
    }

    fn await_output(&mut self, marker: &str) -> String {
        let mut reply = Value::Null;
        crate::gate::await_gate_activity(
            test_deadline(TEST_LOADED_PROCESS_DEADLINE),
            || {
                reply = self.inspector.inspect_for_observer().data;
                self.client.as_ref().unwrap().is_finished()
                    || reply["output_tail"]
                        .as_str()
                        .is_some_and(|tail| tail.contains(marker))
            },
            || format!("gate never said {marker}"),
        );
        if reply["active"] != true {
            self.finish();
            panic!("gate ended before {marker}");
        }
        reply["attempt_id"].as_str().unwrap().to_owned()
    }

    fn finish(&mut self) {
        let (raw, stdout, stderr) = self.client.take().unwrap().join().unwrap();
        assert_broker_success(raw, &stdout, &stderr);
        assert!(String::from_utf8_lossy(&stdout).contains("scan complete"));
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            let status = self.inspector.inspect_for_observer();
            if let Some(id) = status.data["attempt_id"].as_str() {
                self.inspector.cancel(id);
            }
            let _ = client.join();
        }
    }
}

#[test]
fn concurrent_cache_misses_name_the_holding_gate_and_follow_its_worker() {
    let (_temp, repo) = test_repository();
    for name in ["atomic_file.py", "lock_context.py", "tree_check_memo.py"] {
        let source = seeddesk_test_seal::checkout().join("scripts").join(name);
        write_repo_file(&repo, name, fs::read(source).unwrap());
        run_git(&repo, &["add", name]);
    }
    install_fake_gate_script(
        &repo,
        "test_jobs.py",
        SCAN,
        "check:\n\t@python3 -B test_jobs.py check\n",
        "scan fixture",
    );
    let first = ChatWorkspace::create(&repo, 1871).unwrap();
    let second = ChatWorkspace::create(&repo, 1872).unwrap();
    commit_repo_file(&first.path, "README.md", "first", "first tree");
    commit_repo_file(&second.path, "README.md", "second", "second tree");
    let mut holder = Scan::start(&first, 1871);
    let attempt = holder.await_output("worker ready");
    let mut control = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(first.path.join("target/scan"))
        .unwrap();
    let mut waiter = Scan::start(&second, 1872);
    waiter.await_output("cache miss");
    let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
    let summary = loop {
        let reply = waiter.inspector.inspect(&GateInspectionRequest::default());
        if reply.data["tree_check_scan_slot"].is_object() {
            break reply;
        }
        assert!(
            reply.data["active"] == true && !seeddesk_test_seal::hang_guard::passed(deadline),
            "missing scan evidence: {:?}",
            waiter.inspector.inspect_for_observer()
        );
        // sleep: exempt procfs has no notification for entering the kernel flock queue.
        #[allow(clippy::disallowed_methods)]
        seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(10))).unwrap();
    };
    let slot = &summary.data["tree_check_scan_slot"];
    assert_eq!(summary.data["queued"], true);
    assert_eq!(slot["state"], "queued");
    assert_eq!(slot["chat_id"], first.identity);
    assert_eq!(slot["attempt_id"], attempt);
    assert_eq!(slot["holder_alive"], true);
    assert!(summary.summary.contains(&attempt));
    assert!(holder
        .inspector
        .inspect_for_observer()
        .data
        .get("tree_check_scan_slot")
        .is_none());

    let mut observer = ProgressEvidence::default();
    let mut previous = slot["progress"].clone();
    for command in b"abcdefgh" {
        control.write_all(&[*command]).unwrap();
        holder.await_output(&format!("worker read {}", char::from(*command)));
        let data = waiter.inspector.inspect_for_observer().data;
        let progress = &data["tree_check_scan_slot"]["progress"];
        assert_ne!(progress, &previous, "{data}");
        previous = progress.clone();
        let (status, wake) = observer.observe(&data);
        assert!(status.contains("shared scan slot"), "{data}");
        assert!(wake.is_none(), "{wake:?}");
    }
    // A gate label left by a different acquisition cannot name this holder.
    let shared = crate::shared_seeddesk_state_directory(&first.common_git_directory).unwrap();
    let label = shared.join("tree-check-cache/tree-checks/.scan.gate");
    let mut stale: Value = serde_json::from_slice(&fs::read(&label).unwrap()).unwrap();
    stale["nonce"] = json!("stale");
    seeddesk_atomic_file::write(label, stale.to_string()).unwrap();
    let unnamed = waiter.inspector.inspect_for_observer().data;
    assert_eq!(unnamed["tree_check_scan_slot"]["state"], "queued");
    assert!(unnamed["tree_check_scan_slot"]["chat_id"].is_null());
    assert!(unnamed["tree_check_scan_slot"]["attempt_id"].is_null());
    control.write_all(b"q").unwrap();
    holder.finish();
    waiter.finish();
}
