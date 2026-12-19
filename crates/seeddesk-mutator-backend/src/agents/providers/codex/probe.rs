//! Disposable app-server exchange. The model sees only synthetic turns on
//! loopback in the worker's private network namespace. Check its actual input
//! after every reopen, so a successful but empty continuation fails.
use super::{
    questions::{decode_input, input_reply},
    requests::*,
};
use crate::{
    agents::{
        codex_fork::{self, Fork},
        read_bounded_agent_line,
    },
    AgentModel, Backend,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::mpsc::{self, Receiver},
};

const ROOT: &str = "SEEDDESK_ROOT_INPUT";
const RESUME: &str = "SEEDDESK_RESUMED_INPUT";
const CHILD: &str = "SEEDDESK_CHILD_INPUT";
const AFTER: &str = "SEEDDESK_AFTER_COMPACTION";
const LEAF: &str = "SEEDDESK_LEAF_INPUT";
const SUMMARY: &str = "SEEDDESK_COMPACTED_CONTEXT";
const OBJECTIVE: &str = "SEEDDESK_SYNTHETIC_GOAL";
const LIMIT: usize = 4 * 1024 * 1024;

struct Provider {
    url: String,
    inputs: Receiver<Value>,
}

impl Provider {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let (sender, inputs) = mpsc::sync_channel(16);
        // Owned by the one-shot sandbox process. Its exit closes the
        // listener even if a broken CLI left a connection half-open.
        std::thread::Builder::new()
            .name("codex-loopback".into())
            .spawn(move || {
                let mut sequence = 0;
                for stream in listener.incoming().flatten() {
                    let _ = respond(stream, &mut sequence, &sender);
                }
            })?;
        Ok(Self { url, inputs })
    }
    fn expect(&self, model: AgentModel, markers: &[&str]) -> Result<()> {
        let body = self
            .inputs
            .try_recv()
            .context("missing loopback Responses request")?;
        ensure!(body["model"] == model.id(), "changed model");
        ensure!(
            body["reasoning"]["effort"] == "high",
            "changed reasoning.effort"
        );
        ensure!(body["service_tier"] == "priority", "changed service_tier");
        let input = body["input"].as_array().context("missing model input")?;
        let mut remaining = input.iter();
        for marker in markers {
            ensure!(
                remaining.any(|item| {
                    match item["type"].as_str() {
                        Some("message") => item["content"].as_array().is_some_and(|parts| {
                            parts.iter().any(|part| {
                                part["text"]
                                    .as_str()
                                    .is_some_and(|text| text.contains(marker))
                            })
                        }),
                        Some("compaction") => item["encrypted_content"] == *marker,
                        Some("function_call_output") => {
                            item["call_id"] == "probe-question"
                                && item["output"]
                                    .as_str()
                                    .is_some_and(|out| out.contains(marker))
                        }
                        _ => false,
                    }
                }),
                "missing synthetic marker {marker}"
            );
        }
        Ok(())
    }
}

fn respond(
    mut stream: TcpStream,
    sequence: &mut usize,
    sender: &mpsc::SyncSender<Value>,
) -> Result<()> {
    let mut reader = BufReader::new((&stream).take((LIMIT + 65536) as u64));
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let post = line.starts_with("POST /v1/responses ");
    let mut size = None;
    loop {
        line.clear();
        ensure!(reader.read_line(&mut line)? > 0, "incomplete HTTP header");
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                size = Some(value.trim().parse::<usize>()?);
            }
        }
    }
    if !post {
        // Decline WebSocket negotiation. Codex then uses HTTP streaming.
        stream.write_all(
            b"HTTP/1.1 426 Upgrade Required\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        )?;
        return Ok(());
    }
    let size = size
        .filter(|n| *n <= LIMIT)
        .context("invalid request length")?;
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    let body: Value = serde_json::from_slice(&bytes)?;
    let compact = body["input"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
    });
    sender
        .try_send(body)
        .map_err(|_| anyhow::anyhow!("unexpected model request"))?;
    *sequence += 1;
    let n = *sequence;
    let item = if compact {
        json!({"type":"compaction","encrypted_content":SUMMARY})
    } else if n == 1 {
        let arguments = json!({"questions":[{"id":"choice","header":"Example","question":"Choose a label","options":[{"label":"Left","description":"Left label"},{"label":"Right","description":"Right label"}]}]});
        json!({"type":"function_call","id":"probe-call","call_id":"probe-question","name":"request_user_input","arguments":arguments.to_string()})
    } else {
        json!({"type":"message","id":format!("probe-message-{n}"),"role":"assistant","content":[{"type":"output_text","text":format!("SEEDDESK_ANSWER_{n}")}]})
    };
    let id = format!("probe-response-{n}");
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    )?;
    for event in [
        json!({"type":"response.created","response":{"id":id,"status":"in_progress"}}),
        json!({"type":"response.output_item.done","item":item}),
        json!({"type":"response.completed","response":{"id":id,"status":"completed","usage":{"input_tokens":78,"output_tokens":45,"total_tokens":123}}}),
    ] {
        write!(
            stream,
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap_or_default()
        )?;
    }
    Ok(())
}

struct Server {
    child: Child,
    reader: BufReader<ChildStdout>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.child.stdin.take();
        let _ = self.child.wait();
    }
}

impl Server {
    fn open(cli: &Path, home: &Path, provider: &Provider) -> Result<Self> {
        fs::create_dir_all(home)?;
        let config = format!(
            r#"openai_base_url="{}"
analytics.enabled=false
feedback.enabled=false
check_for_update_on_startup=false
features.default_mode_request_user_input=true
cli_auth_credentials_store="file"
"#,
            provider.url
        );
        seeddesk_atomic_file::write(home.join("config.toml"), config)?;
        let mut child = Command::new(cli)
            .env("CODEX_HOME", home)
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let reader = BufReader::new(child.stdout.take().context("missing stdout")?);
        let mut server = Self { child, reader };
        server.rpc(codex_initialize_request(true))?;
        server.send(json!({"method":"initialized","params":{}}))?;
        Ok(server)
    }
    fn send(&mut self, message: Value) -> Result<()> {
        let stdin = self.child.stdin.as_mut().context("missing stdin")?;
        writeln!(stdin, "{message}")?;
        stdin.flush()?;
        Ok(())
    }
    fn read(&mut self) -> Result<Value> {
        let mut line = Vec::new();
        ensure!(
            read_bounded_agent_line(&mut self.reader, &mut line, LIMIT)? > 0,
            "app-server exited"
        );
        serde_json::from_slice(&line).context("invalid JSON-RPC frame")
    }
    fn rpc(&mut self, request: Value) -> Result<Value> {
        let id = request["id"].clone();
        let method = request["method"].clone();
        self.send(request)?;
        loop {
            let message = self.read()?;
            if message.get("method").is_none() && message["id"] == id {
                ensure!(
                    message["error"].is_null() && message["result"].is_object(),
                    "{method} failed or omitted result"
                );
                return Ok(message["result"].clone());
            }
            ensure!(
                message.get("id").is_none(),
                "{method} interrupted by an unexpected server request"
            );
        }
    }
    fn turn(
        &mut self,
        thread: &str,
        model: AgentModel,
        fork: Option<&Fork>,
        text: &str,
    ) -> Result<()> {
        let mut request = turn_start_request(20, thread, text, 1, model, fork);
        if fork.is_none() {
            request["params"]["model"] = json!(model.id());
            request["params"]["cyberAccessProgram"] = json!("standard");
            request["params"]["effort"] = json!("high");
            request["params"]["serviceTier"] = json!("priority");
        }
        let result = self.rpc(request)?;
        let turn = result["turn"]["id"]
            .as_str()
            .context("turn/start omitted turn.id")?;
        self.events(thread, Some(turn), text == ROOT)
    }

    fn events(&mut self, thread: &str, expected: Option<&str>, ask: bool) -> Result<()> {
        let mut question = None;
        let (mut started, mut answer, mut usage, mut resolved) = (false, false, false, false);
        loop {
            let event = self.read()?;
            let params = &event["params"];
            if params["threadId"] != thread {
                continue;
            }
            match event["method"].as_str() {
                Some("turn/started") => {
                    started = expected.is_none_or(|turn| params["turn"]["id"] == turn)
                }
                Some("item/tool/requestUserInput") => {
                    let input = decode_input(&event["id"], params)?;
                    ensure!(
                        ask && input.thread_id == thread
                            && Some(input.turn_id.as_str()) == expected
                            && input.questions.len() == 1
                            && input.questions[0].id == "choice",
                        "unexpected question identity"
                    );
                    question = Some(event["id"].clone());
                    // Start metering at a blocking question so an autonomous
                    // continuation cannot race the synthetic first turn.
                    self.rpc(json!({"method":"thread/goal/set","id":21,"params":{"threadId":thread,"objective":OBJECTIVE,"status":"active","tokenBudget":50}}))?;
                    self.send(input_reply(
                        &event["id"],
                        std::iter::once(("choice", "Left")),
                    ))?;
                }
                Some("serverRequest/resolved") => {
                    resolved = question.as_ref() == params.get("requestId")
                }
                Some("item/completed") => {
                    let item = &params["item"];
                    if expected.is_none() {
                        answer |= item["type"] == "contextCompaction" && item["id"].is_string();
                    } else {
                        answer |= item["type"] == "agentMessage"
                            && item["text"]
                                .as_str()
                                .is_some_and(|t| t.starts_with("SEEDDESK_ANSWER_"));
                    }
                }
                Some("thread/tokenUsage/updated") => usage |= codex_token_totals(&event).is_some(),
                Some("turn/completed") => {
                    ensure!(
                        started
                            && params["turn"]["status"] == "completed"
                            && expected.is_none_or(|turn| params["turn"]["id"] == turn),
                        "invalid turn/started or turn/completed"
                    );
                    ensure!(answer, "missing item/completed");
                    ensure!(
                        expected.is_none() || usage,
                        "missing thread/tokenUsage/updated"
                    );
                    ensure!(
                        !ask || (question.is_some() && resolved),
                        "missing question or serverRequest/resolved"
                    );
                    return Ok(());
                }
                Some("error") if params["willRetry"] != true => {
                    bail!("turn error from synthetic provider")
                }
                _ => {}
            }
        }
    }
}

fn import(
    root: &Path,
    source: &Path,
    thread: &str,
    model: AgentModel,
    depth: usize,
) -> Result<(PathBuf, Fork, Value)> {
    let (path, matched, prefix) = codex_fork::discover(source, thread)?;
    ensure!(matched == model, "wrong model mapping");
    let bytes = fs::read(&path)?;
    prefix.verify(&bytes)?;
    let snapshot = codex_fork::snapshot(source, thread, &path, bytes)?;
    prefix.verify_snapshot(&snapshot)?;
    ensure!(
        snapshot.files.len() == depth
            && snapshot.fork.effort == "high"
            && snapshot.fork.explicit_standard
            && snapshot.fork.service_tier.as_deref() == Some("priority"),
        "incorrect native lineage or settings"
    );
    let chat = uuid::Uuid::new_v4().simple().to_string();
    codex_fork::stage(root, &chat, model, &snapshot)?;
    let private = crate::agents::provider_state::private_provider_state(root, &chat, model)?;
    for (file, data) in &snapshot.files {
        ensure!(
            fs::read(private.join(file))? == *data,
            "changed native bytes"
        );
    }
    let goal = codex_fork::staged_goal(&private)?
        .context("missing native goal")?
        .restore_params(thread);
    ensure!(
        goal["tokenBudget"] == 3877 && goal["objective"] == OBJECTIVE,
        "wrong native goal or remaining tokenBudget"
    );
    Ok((private, snapshot.fork, goal))
}

fn fork(
    server: &mut Server,
    cwd: &Path,
    model: AgentModel,
    fork: &Fork,
    goal: &Value,
) -> Result<String> {
    server.rpc(fork_index_request(None, false))?;
    let restored =
        server.rpc(json!({"id":FORK_GOAL_REQUEST_ID,"method":"thread/goal/set","params":goal}))?;
    verify_goal(&restored["goal"], goal)?;
    let result = server.rpc(thread_fork_request(
        cwd,
        model,
        "Synthetic continuation",
        fork,
    ))?;
    verify_settings(&result, model, fork)?;
    let child = thread_id(&result)?;
    ensure!(child != fork.thread, "fork reused source");
    let actual = server.rpc(
        json!({"id":VERIFY_GOAL_REQUEST_ID,"method":"thread/goal/get","params":{"threadId":child}}),
    )?;
    let mut expected = goal.clone();
    expected["threadId"] = json!(child);
    verify_goal(&actual["goal"], &expected)?;
    Ok(child)
}

fn thread_id(result: &Value) -> Result<String> {
    let id = result["thread"]["id"]
        .as_str()
        .context("missing thread.id")?;
    codex_fork::validate_thread(id)?;
    ensure!(result["thread"]["path"].is_string(), "missing thread.path");
    Ok(id.into())
}

pub(super) fn exercise(cli: &Path, cwd: &Path) -> Result<()> {
    let model = AgentModel::ALL
        .into_iter()
        .find(|m| {
            m.backend() == Some(Backend::Codex)
                && m.codex_access_program().is_none()
                && m.codex_reasoning_effort().is_none()
        })
        .context("no ordinary Codex model")?;
    let provider = Provider::start()?;
    let native = cwd.join("native");
    let mut server = Server::open(cli, &native, &provider).context("initialize")?;
    let mut start = thread_start_request_with_sandbox(
        cwd,
        model,
        "Synthetic conversation",
        "danger-full-access",
    );
    start["params"]["config"] = json!({"model_reasoning_effort":"high"});
    start["params"]["serviceTier"] = json!("priority");
    start["params"]["historyMode"] = json!("paginated");
    let result = server.rpc(start)?;
    ensure!(result["model"] == model.id(), "thread/start model");
    let root = thread_id(&result)?;
    server
        .turn(&root, model, None, ROOT)
        .context("initial turn and question")?;
    provider
        .expect(model, &[ROOT])
        .context("initial model call")?;
    provider
        .expect(model, &[ROOT, "Left"])
        .context("question reply")?;
    let goal = server.rpc(json!({
        "id":22,"method":"thread/goal/set",
        "params":{"threadId":root,"tokenBudget":4000,"status":"paused"}
    }))?;
    ensure!(goal["goal"]["tokensUsed"] == 123, "goal accounting changed");
    drop(server);

    let mut server = Server::open(cli, &native, &provider)?;
    let mut resume = thread_resume_request(cwd, &root, model, "Synthetic conversation");
    resume["params"]["config"] = json!({"model_reasoning_effort":"high"});
    resume["params"]["serviceTier"] = json!("priority");
    ensure!(
        thread_id(&server.rpc(resume)?)? == root,
        "thread/resume identity"
    );
    server
        .turn(&root, model, None, RESUME)
        .context("resumed turn")?;
    provider
        .expect(model, &[ROOT, "Left", "SEEDDESK_ANSWER_2", RESUME])
        .context("resume")?;
    drop(server);

    let (private, source, goal) = import(cwd, &native, &root, model, 1).context("native import")?;
    let mut server = Server::open(cli, &private, &provider)?;
    let child = fork(&mut server, cwd, model, &source, &goal).context("native fork")?;
    server
        .turn(&child, model, Some(&source), CHILD)
        .context("fork turn")?;
    provider
        .expect(
            model,
            &[
                ROOT,
                "Left",
                "SEEDDESK_ANSWER_2",
                RESUME,
                "SEEDDESK_ANSWER_3",
                CHILD,
            ],
        )
        .context("first fork")?;
    server.rpc(json!({"id":23,"method":"thread/compact/start","params":{"threadId":child}}))?;
    server.events(&child, None, false).context("compaction")?;
    provider
        .expect(model, &[ROOT, RESUME, CHILD])
        .context("compaction input")?;
    server
        .turn(&child, model, Some(&source), AFTER)
        .context("post-compaction turn")?;
    provider
        .expect(model, &[SUMMARY, AFTER])
        .context("compacted turn")?;
    drop(server);
    ensure!(
        codex_fork::recover_created(&private, &source)?.is_some_and(|(id, _)| id == child),
        "could not recover the native fork"
    );
    let (second, source, goal) =
        import(cwd, &private, &child, model, 2).context("fork ancestry import")?;
    let mut server = Server::open(cli, &second, &provider)?;
    let leaf = fork(&mut server, cwd, model, &source, &goal).context("fork of fork")?;
    drop(server);
    let mut server = Server::open(cli, &second, &provider)?;
    let mut resume = thread_resume_request(cwd, &leaf, model, "Synthetic continuation");
    apply_fork_settings(&mut resume, &source);
    let result = server.rpc(resume)?;
    ensure!(thread_id(&result)? == leaf, "resumed a different fork");
    verify_settings(&result, model, &source).context("resumed fork settings")?;
    server
        .turn(&leaf, model, Some(&source), LEAF)
        .context("second fork turn")?;
    provider
        .expect(model, &[SUMMARY, AFTER, "SEEDDESK_ANSWER_6", LEAF])
        .context("second fork")?;
    Ok(())
}
