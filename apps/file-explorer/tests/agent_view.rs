//! File Explorer makes itself non-dumpable at the start of `main` in the agent
//! view, before the launch-helper branch runs, and leaves ordinary runs alone.
use seeddesk_app_file_browser::{
    agent_view::CHAT_ENVIRONMENT, child::ReapChild, test_support::Directory,
    worker::LAUNCH_ARGUMENT,
};
use std::{
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

#[test]
fn main_protects_only_the_agent_view_before_the_launch_branch() {
    let root = Directory::new("file-explorer-agent-view");
    let probe = root.path.join("probe.sh");
    seeddesk_atomic_file::write(
        &probe,
        "#!/bin/sh\nif cat \"/proc/$PPID/environ\" >/dev/null 2>&1; then printf readable; else printf refused; fi > \"$WITNESS.new\" && mv -- \"$WITNESS.new\" \"$WITNESS\"\n",
    )
    .expect("write probe script");
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755))
        .expect("mark probe executable");

    let run = |chat: Option<&str>, witness_name: &str| -> String {
        let witness = root.path.join(witness_name);
        let mut command = Command::new(env!("CARGO_BIN_EXE_file-explorer"));
        command
            .arg(LAUNCH_ARGUMENT)
            .arg(&probe)
            .env("WITNESS", &witness)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        match chat {
            Some(value) => {
                command.env(CHAT_ENVIRONMENT, value);
            }
            None => {
                command.env_remove(CHAT_ENVIRONMENT);
            }
        }
        let mut child = command.spawn().expect("start file-explorer launch helper");
        let owned = ReapChild(&mut child);
        let status = owned
            .0
            .wait()
            .expect("wait for file-explorer launch helper");
        assert!(status.success(), "launch helper failed: {status}");
        std::fs::read_to_string(&witness).expect("read witness")
    };

    assert_eq!(run(Some("7"), "witness-agent-view"), "refused");
    assert_eq!(run(None, "witness-ordinary"), "readable");
}
