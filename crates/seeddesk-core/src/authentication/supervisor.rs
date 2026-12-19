//! Bounded asynchronous supervision; no PAM module ever runs in the broker.
use super::helper::{fault, Message, HELPER_ARGUMENT, TIMEOUT, WIRE_LIMIT};
use crate::desktop_protocol::{
    AuthenticationOutcome as Outcome, CredentialFault as Fault, SessionCredential, SessionPrompt,
    SessionResponse, MAX_SESSION_SECRET_BYTES,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_wait::{Interest, Receiver, Sender};
use std::{
    io::Read,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, Stdio},
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};

pub enum Control {
    Respond {
        serial: u64,
        response: SessionResponse,
    },
    Cancel,
}
pub enum Update {
    Prompt(SessionPrompt),
    Finished(Outcome),
}

/// The worker owns this bounded queue, child, deadline and cleanup. Dropping
/// the broker's sender cancels, including broker shutdown. No worker detaches
/// a PAM child on an error path.
pub fn start(
    uid: u32,
    user: String,
    vt: u8,
    credential: SessionCredential,
    mut publish: impl FnMut(Update) -> bool + Send + 'static,
) -> std::io::Result<Sender<Control>> {
    let (sender, receiver) = seeddesk_wait::sync_channel(1)?;
    std::thread::Builder::new()
        .name("seeddesk-pam-supervisor".to_owned())
        .spawn(move || {
            let outcome = supervise(uid, &user, vt, credential, &receiver, &mut publish)
                .unwrap_or_else(supervision_failure);
            publish(Update::Finished(outcome));
        })?;
    Ok(sender)
}
fn supervision_failure(error: anyhow::Error) -> Outcome {
    tracing::error!(event = "unlock_helper_failed", error = %format_args!("{error:#}"),
        "the unlock helper could not start or finish");
    fault(Fault::HelperFailed)
}

struct Helper(Child);
fn spawn_helper(mut command: Command) -> std::io::Result<Helper> {
    // Command retains its configured Stdio after spawn. Drop that parent-side
    // copy of the child's socket before supervision, or a completed helper
    // can never produce EOF on the supervisor's endpoint.
    command.spawn().map(Helper)
}
impl Drop for Helper {
    fn drop(&mut self) {
        // Includes module subprocesses still in the helper's process group.
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGKILL);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn supervise(
    uid: u32,
    user: &str,
    vt: u8,
    credential: SessionCredential,
    controls: &Receiver<Control>,
    publish: &mut impl FnMut(Update) -> bool,
) -> Result<Outcome> {
    let login = crate::login_session::LoginSession::from_process_environment()?;
    let placement = login.placement().context("the unlock login has ended")?;
    ensure!(
        placement.belongs_to(uid),
        "the unlock login belongs to another user"
    );
    let credentials = crate::broker_credentials::BrokerCredentials::current();
    verify_helper_credentials(credentials, uid, &placement, || {
        crate::login_session::session_containing_process(std::process::id())
    })?;
    let (stream, child_stream) = UnixStream::pair()?;
    let mut command = helper_command(uid, user, vt, credential, child_stream);
    let parent = unsafe { libc::getpid() };
    // SAFETY: only async-signal-safe syscalls between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::setpgid(0, 0) != 0
                || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                || libc::getppid() != parent
            {
                return Err(std::io::Error::last_os_error());
            }
            let limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0
                || libc::prctl(libc::PR_SET_DUMPABLE, 0) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    crate::descriptor_limit::for_child(&mut command);
    let helper = spawn_helper(command)?;
    // spawn returns after exec. Confirm the child inherited the adopted
    // login, rather than accepting UID equality as proof of placement.
    verify_helper_login(
        &placement,
        crate::login_session::session_containing_process(helper.0.id()),
    )?;
    supervise_child(helper, stream, controls, publish, TIMEOUT)
}

fn helper_command(
    uid: u32,
    user: &str,
    vt: u8,
    credential: SessionCredential,
    child_stream: UnixStream,
) -> Command {
    let mut command = Command::new("/proc/self/exe");
    // Enter the installed executable with broker credentials. Its
    // helper entry permanently takes this account's credentials before policy
    // reads/PAM and reinstates PDEATHSIG/dumpability after that UID change.
    command
        .args([
            HELPER_ARGUMENT,
            &uid.to_string(),
            user,
            &vt.to_string(),
            credential.name(),
        ])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C.UTF-8");
    // No runtime directory: the typed passphrase is checked and goes nowhere
    // else, so no PAM module, including one an administrator adds, can find
    // the session's keyring or any other per-user service from here.
    command
        .stdin(Stdio::from(OwnedFd::from(child_stream)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn verify_helper_login(
    adopted: &crate::login_session::SessionPlacement,
    actual: Option<crate::login_session::SessionPlacement>,
) -> Result<()> {
    ensure!(
        actual.as_ref() == Some(adopted),
        "the unlock helper is outside the adopted login scope"
    );
    Ok(())
}

fn verify_helper_credentials(
    credentials: crate::broker_credentials::BrokerCredentials,
    uid: u32,
    adopted: &crate::login_session::SessionPlacement,
    own: impl FnOnce() -> Option<crate::login_session::SessionPlacement>,
) -> Result<()> {
    credentials.validate_session(uid)?;
    verify_helper_login(adopted, own())
}

/// The PAM helper answering a credential check, which a module can stall.
const PAM_HELPER: crate::clock::Watchdog =
    crate::clock::Watchdog::named("authentication.pam_helper");

fn supervise_child(
    helper: Helper,
    stream: UnixStream,
    controls: &Receiver<Control>,
    publish: &mut impl FnMut(Update) -> bool,
    timeout: Duration,
) -> Result<Outcome> {
    supervise_child_loop(
        helper,
        stream,
        controls,
        publish,
        timeout,
        #[cfg(test)]
        &mut |_| TestTurn::default(),
    )
}

/// Content-free observations for deterministic subprocess schedules. Only test
/// builds have this observer; it changes neither the executor nor the protocol.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Observation {
    Started,
    Buffered(usize),
    Final,
    Eof,
    Cancelled,
    Waiting,
}

/// Observer response to Observation::Waiting: extra test FDs to wake on (since the test relays
/// helper bytes only while observing) and whether to take another turn immediately while holding
/// the helper.
#[cfg(test)]
#[derive(Debug, Default)]
pub(super) struct TestTurn {
    pub(super) wakes: Vec<std::os::fd::RawFd>,
    pub(super) again: bool,
}

#[cfg(test)]
pub(super) fn supervise_fixture(
    child: Child,
    stream: UnixStream,
    controls: &Receiver<Control>,
    publish: &mut impl FnMut(Update) -> bool,
    observe: &mut dyn FnMut(Observation) -> TestTurn,
) -> Result<Outcome> {
    supervise_child_loop(Helper(child), stream, controls, publish, TIMEOUT, observe)
}

fn supervise_child_loop(
    helper: Helper,
    mut stream: UnixStream,
    controls: &Receiver<Control>,
    publish: &mut impl FnMut(Update) -> bool,
    timeout: Duration,
    #[cfg(test)] observe: &mut dyn FnMut(Observation) -> TestTurn,
) -> Result<Outcome> {
    stream.set_nonblocking(true)?;
    let deadline = PAM_HELPER.deadline(timeout);
    // The helper is this thread's own unreaped child, so its pidfd announces
    // its exit while the zombie keeps its process group reserved.
    let exit = seeddesk_wait::Process::of_child(&helper.0)?;
    let mut bytes = super::PrivateBytes(Vec::new());
    let mut pending = None;
    let mut serial = 0;
    let mut final_outcome = None;
    let mut cancelled = false;
    let mut eof = false;
    #[cfg(test)]
    observe(Observation::Started);
    loop {
        if !cancelled {
            match controls.try_recv() {
                Ok(Control::Cancel) | Err(TryRecvError::Disconnected) => {
                    cancelled = true;
                    // Let PAM unwind its conversation and run failure accounting
                    // and its configured delay. The original deadline still
                    // bounds modules which do not return after disconnection.
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    #[cfg(test)]
                    observe(Observation::Cancelled);
                }
                Ok(Control::Respond { serial, response }) => {
                    if pending != Some(serial) {
                        bail!("stale PAM response");
                    }
                    if response.as_str().len() > MAX_SESSION_SECRET_BYTES
                        || response.as_str().contains('\0')
                    {
                        return Ok(fault(Fault::SecretTooLong));
                    }
                    super::helper::write_message(
                        &mut stream,
                        &Message::Response { serial, response },
                    )?;
                    pending = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if PAM_HELPER.expired(deadline) {
            return Ok(fault(if cancelled {
                Fault::Cancelled
            } else {
                Fault::TimedOut
            }));
        }
        if cancelled {
            if exited_successfully(&helper.0)?.is_some() {
                return Ok(fault(Fault::Cancelled));
            }
            #[cfg(test)]
            let turn = observe(Observation::Waiting);
            await_turn(
                &[exit.as_fd()],
                deadline,
                #[cfg(test)]
                &turn,
            )?;
            continue;
        }
        let mut chunk = [0; 4096];
        match stream.read(&mut chunk) {
            Ok(0) => {
                #[cfg(test)]
                if !eof {
                    observe(Observation::Eof);
                }
                eof = true;
            }
            Ok(count) => {
                bytes.extend_from_slice(&chunk[..count]);
                #[cfg(test)]
                observe(Observation::Buffered(bytes.len()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.into()),
        }
        if bytes.len() > WIRE_LIMIT + 4 {
            bail!("PAM helper output exceeds limit");
        }
        if bytes.len() >= 4 {
            let size = u32::from_be_bytes(bytes[..4].try_into()?) as usize;
            if size > WIRE_LIMIT {
                bail!("PAM frame exceeds limit");
            }
            if bytes.len() >= size + 4 {
                let message: Message = serde_json::from_slice(&bytes[4..size + 4])?;
                super::zero_bytes(&mut bytes[..size + 4]);
                bytes.drain(..size + 4);
                if final_outcome.is_some() || pending.is_some() {
                    bail!("unexpected PAM helper output");
                }
                match message {
                    Message::Prompt(prompt) if prompt.valid() && prompt.serial == serial + 1 => {
                        serial = prompt.serial;
                        pending = Some(serial);
                        if !publish(Update::Prompt(prompt)) {
                            cancelled = true;
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                        }
                    }
                    Message::Finished(outcome) => {
                        final_outcome = Some(outcome);
                        #[cfg(test)]
                        observe(Observation::Final);
                    }
                    _ => bail!("invalid PAM helper output"),
                }
                continue;
            }
        }
        // Observe exit without reaping. The process-group identity remains
        // reserved until Drop kills descendants and reaps the exact child.
        if let Some(success) = exited_successfully(&helper.0)? {
            if !success {
                bail!("PAM helper failed");
            }
            // The child can write and exit between our read and waitid.
            // Drain through EOF before deciding that its final frame is absent.
            if !eof {
                #[cfg(test)]
                let turn = observe(Observation::Waiting);
                await_turn(
                    &[stream.as_fd()],
                    deadline,
                    #[cfg(test)]
                    &turn,
                )?;
                continue;
            }
            if !bytes.is_empty() {
                bail!("PAM helper failed");
            }
            return final_outcome
                .ok_or_else(|| anyhow::anyhow!("PAM helper exited without a final result"));
        }
        #[cfg(test)]
        let turn = observe(Observation::Waiting);
        let mut events = vec![controls.as_fd(), exit.as_fd()];
        if !eof {
            events.push(stream.as_fd());
        }
        await_turn(
            &events,
            deadline,
            #[cfg(test)]
            &turn,
        )?;
    }
}

fn await_turn(
    events: &[BorrowedFd<'_>],
    deadline: Instant,
    #[cfg(test)] turn: &TestTurn,
) -> std::io::Result<()> {
    #[cfg(test)]
    if turn.again {
        return Ok(());
    }
    // SAFETY: the test's observer names descriptors it keeps open for the
    // whole supervision, which outlives this wait.
    #[cfg(test)]
    let test_wakes = turn
        .wakes
        .iter()
        .map(|fd| unsafe { BorrowedFd::borrow_raw(*fd) })
        .collect::<Vec<_>>();
    #[cfg(not(test))]
    let test_wakes: [BorrowedFd<'_>; 0] = [];
    let descriptors = events
        .iter()
        .chain(&test_wakes)
        .map(|fd| (*fd, Interest::Readable))
        .collect::<Vec<_>>();
    seeddesk_wait::first_ready(&descriptors, &PAM_HELPER.until(deadline)).map(|_| ())
}

fn exited_successfully(child: &Child) -> std::io::Result<Option<bool>> {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    // SAFETY: waitid initializes this siginfo for our own unreaped child.
    if unsafe {
        libc::waitid(
            libc::P_PID,
            child.id(),
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok((unsafe { info.si_pid() } != 0)
        .then(|| info.si_code == libc::CLD_EXITED && unsafe { info.si_status() } == 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::SessionPromptStyle;

    #[test]
    fn account_unlock_requires_the_adopted_scope_and_refuses_root() {
        use crate::{broker_credentials::BrokerCredentials, login_session::SessionPlacement};
        let adopted = SessionPlacement {
            id: "7".into(),
            scope: "/sys/fs/cgroup/user.slice/user-1000.slice/session-7.scope".into(),
        };
        assert!(verify_helper_credentials(
            BrokerCredentials::from_effective_uid(0),
            1000,
            &adopted,
            || panic!("root must be refused before observing the scope")
        )
        .is_err());
        verify_helper_credentials(
            BrokerCredentials::from_effective_uid(1000),
            1000,
            &adopted,
            || Some(adopted.clone()),
        )
        .unwrap();
        for actual in [
            None,
            Some(SessionPlacement {
                id: "8".into(),
                scope: "/sys/fs/cgroup/user.slice/user-1000.slice/session-8.scope".into(),
            }),
        ] {
            assert!(verify_helper_credentials(
                BrokerCredentials::Account(1000),
                1000,
                &adopted,
                || actual.clone()
            )
            .is_err());
            assert!(verify_helper_login(&adopted, actual).is_err());
        }
        assert!(verify_helper_credentials(
            BrokerCredentials::Account(1001),
            1000,
            &adopted,
            || panic!("a foreign account must be refused before placement reads")
        )
        .is_err());
        verify_helper_login(&adopted, Some(adopted.clone())).unwrap();
    }

    #[test]
    fn login_and_spawn_failures_are_not_pam_policy_failures() {
        for error in [
            anyhow::anyhow!("the unlock login has ended"),
            anyhow::Error::from(std::io::Error::from_raw_os_error(libc::EACCES)),
        ] {
            assert_eq!(supervision_failure(error), fault(Fault::HelperFailed));
        }
    }

    // Exercise actual process exit, partial wire framing and cancellation;
    // none of these tests starts PAM or reads an account credential.
    fn fixture(
        script: &str,
        controls: Receiver<Control>,
        mut publish: impl FnMut(Update) -> bool,
        timeout: Duration,
    ) -> Result<Outcome> {
        let (stream, child_stream) = UnixStream::pair().unwrap();
        let mut command = Command::new("python3");
        command
            .args(["-c", script])
            .stdin(Stdio::from(OwnedFd::from(child_stream)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let child = spawn_helper(command).unwrap();
        let pid = child.0.id();
        let result = supervise_child(child, stream, &controls, &mut publish, timeout);
        // The supervisor, including every failure return, already reaped it.
        assert_eq!(
            unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        result
    }
    const SEND_ACCEPTED: &str = "import os,socket,struct,time; s=socket.socket(fileno=0); b=b'{\"Finished\":{\"outcome\":\"accepted\"}}'; s.sendall(struct.pack('!I',len(b))+b); ";

    #[test]
    fn a_success_frame_requires_a_successful_helper_exit() {
        for (tail, accepted) in [("os._exit(0)", true), ("os._exit(23)", false)] {
            let (_sender, receiver) = seeddesk_wait::sync_channel(1).unwrap();
            let result = fixture(
                &format!("{SEND_ACCEPTED}{tail}"),
                receiver,
                |_| true,
                Duration::from_secs(5),
            );
            assert_eq!(
                result.is_ok_and(|outcome| outcome == Outcome::Accepted),
                accepted
            );
        }
    }
    #[test]
    fn timeout_and_cancellation_reap_a_helper_even_after_a_success_frame() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(PAM_HELPER);
        for cancel in [false, true] {
            let (sender, receiver) = seeddesk_wait::sync_channel(1).unwrap();
            let (stream, child_stream) = UnixStream::pair().unwrap();
            let mut command = Command::new("python3");
            command
                .args([
                    "-c",
                    &format!("{SEND_ACCEPTED}import signal; signal.pause()"),
                ])
                .stdin(Stdio::from(OwnedFd::from(child_stream)))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0);
            let child = spawn_helper(command).unwrap();
            let pid = child.0.id();
            let mut saw_final = false;
            let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(180));
            let result = supervise_child_loop(
                child,
                stream,
                &receiver,
                &mut |_| true,
                TIMEOUT,
                &mut |observation| {
                    assert!(
                        !seeddesk_test_seal::hang_guard::passed(guard),
                        "PAM supervisor fixture stalled"
                    );
                    match observation {
                        Observation::Final => {
                            saw_final = true;
                            if cancel {
                                sender.send(Control::Cancel).unwrap();
                            } else {
                                clock.advance(TIMEOUT + Duration::from_secs(1));
                            }
                        }
                        Observation::Cancelled => clock.advance(TIMEOUT + Duration::from_secs(1)),
                        _ => {}
                    }
                    TestTurn::default()
                },
            )
            .unwrap();
            assert!(
                saw_final,
                "the timeout test must first consume the success frame"
            );
            assert_eq!(
                result,
                fault(if cancel {
                    Fault::Cancelled
                } else {
                    Fault::TimedOut
                })
            );
            assert_eq!(
                unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
        }
    }
    #[test]
    fn a_missing_final_result_never_accepts() {
        let (_sender, receiver) = seeddesk_wait::sync_channel(1).unwrap();
        assert!(fixture("pass", receiver, |_| true, Duration::from_secs(5)).is_err());
    }
    #[test]
    fn a_conversation_response_and_helper_exit_finish_without_waiting_for_timeout() {
        let script = r#"
import socket, struct, json, os
s = socket.socket(fileno=0)
def exact(size):
    data = b''
    while len(data) < size:
        part = s.recv(size - len(data))
        assert part
        data += part
    return data
for serial, style in [(1, 'Masked'), (2, 'Visible')]:
    message = json.dumps({'Prompt': {'serial': serial, 'style': style, 'text': 'Factor:'}}).encode()
    s.sendall(struct.pack('!I', len(message)) + message)
    size = struct.unpack('!I', exact(4))[0]
    assert json.loads(exact(size)) == {'Response': {'serial': serial, 'response': 'fixture'}}
message = b'{"Finished":{"outcome":"accepted"}}'
s.sendall(struct.pack('!I', len(message)) + message)
os._exit(0)
"#;
        let (sender, receiver) = seeddesk_wait::sync_channel(1).unwrap();
        let mut prompts = 0;
        let result = fixture(
            script,
            receiver,
            |update| {
                let Update::Prompt(prompt) = update else {
                    panic!("expected prompt");
                };
                prompts += 1;
                sender
                    .send(Control::Respond {
                        serial: prompt.serial,
                        response: SessionResponse::copy_of("fixture").unwrap(),
                    })
                    .unwrap();
                true
            },
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(prompts, 2);
        assert_eq!(result, Outcome::Accepted);
    }
    #[test]
    fn prompt_replies_are_bound_to_one_serial() {
        let script = "import socket,struct,json,signal; s=socket.socket(fileno=0); b=json.dumps({'Prompt':{'serial':1,'style':'Masked','text':'Password:'}}).encode(); s.sendall(struct.pack('!I',len(b))+b); signal.pause()";
        let (sender, receiver) = seeddesk_wait::sync_channel(1).unwrap();
        let mut seen = false;
        let result = fixture(
            script,
            receiver,
            |update| {
                let Update::Prompt(prompt) = update else {
                    panic!("expected prompt");
                };
                assert_eq!(prompt.style, SessionPromptStyle::Masked);
                seen = true;
                sender
                    .send(Control::Respond {
                        serial: 2,
                        response: SessionResponse::copy_of("fixture").unwrap(),
                    })
                    .unwrap();
                true
            },
            Duration::from_secs(5),
        );
        assert!(seen);
        assert!(result.is_err());
    }
    #[test]
    fn every_helper_environment_is_exactly_path_and_lang() {
        for credential in SessionCredential::ALL {
            let (_stream, child_stream) = UnixStream::pair().unwrap();
            let command = helper_command(1000, "seedtest", 9, credential, child_stream);
            let env: std::collections::BTreeMap<_, _> = command
                .get_envs()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.map(|value| value.to_string_lossy().into_owned()),
                    )
                })
                .collect();
            assert_eq!(
                env,
                std::collections::BTreeMap::from([
                    ("LANG".to_owned(), Some("C.UTF-8".to_owned())),
                    (
                        "PATH".to_owned(),
                        Some("/usr/sbin:/usr/bin:/sbin:/bin".to_owned())
                    ),
                ]),
                "{credential:?}"
            );
        }
    }
}
