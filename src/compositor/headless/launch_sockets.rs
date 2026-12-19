//! Which launch a Wayland connection belongs to.
//!
//! A connection on the socket the broker bound for one launch belongs to that
//! launch, whatever process made it: the launch was handed the socket, and a
//! program it starts — a sandbox among them — reaches the desktop through it.
//! A connection on the account's own socket belongs to the launch whose root
//! is among the connecting process's direct ancestors. Joining a launch's
//! process group proves nothing: any process of the broker's session may join
//! any group of it, so a program could otherwise take another launch's
//! desktop tools, clipboard and consents for its own.

use super::actual_clients::ClientProgram;
use super::launches::{HeadlessLaunch, StandIn};
use super::*;

fn launch_of(session: &HeadlessSession, title: &str) -> Option<DesktopApplicationInstance> {
    let window = session.window_id(title);
    session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == window)
        .and_then(|record| record.application_instance)
}

#[test]
fn a_connection_belongs_to_the_launch_whose_socket_it_came_in_on_never_to_a_group_it_joined() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)]).application(
            StandIn::repository("task-manager", "Task Manager", (560, 640)),
        ),
    );
    let before = session.launches().len();
    session.chord(&[keys::LEFT_CTRL, keys::LEFT_SHIFT], keys::ESCAPE);
    let launch = match &session.launches()[before..] {
        [HeadlessLaunch::Started(launch)] if launch.application_id == "task-manager" => {
            launch.clone()
        }
        other => panic!("Ctrl+Shift+Escape did not open Task Manager: {other:?}"),
    };
    // A real process stands as the launch's root; it is never released, so it
    // makes no connection of its own.
    let _held = session
        .launch_client(
            &launch,
            ClientProgram::executable("/usr/bin/sleep".into()).arg("infinity"),
        )
        .expect("register a real process as the launch's root");
    let instance = DesktopApplicationInstance::Launch {
        serial: launch.serial,
    };
    let root = session
        .runtime
        .application_children
        .iter()
        .find(|child| child.instance == instance)
        .expect("the launch is tracked")
        .child
        .id();

    // Another program of the same session joins the launch's process group
    // and connects to the account's socket: it stays a program no launch
    // accounts for.
    let account = session.socket().to_path_buf();
    let mut joined = session.connect_from_another_process_to(&account, Some(root));
    joined.create_window(&mut session, "Joined", (320, 240), None);
    assert_eq!(
        launch_of(&session, "Joined"),
        None,
        "a process that joined the launch's group was taken for the launch"
    );

    // An unrelated process connecting through the launch's own socket is
    // that launch's: the socket is what the launch was given.
    let directory = tempfile::tempdir().expect("a directory for the launch's socket");
    let path = directory.path().join("wayland-0");
    let listener = UnixListener::bind(&path).expect("bind the launch's socket");
    let _listening = session
        .runtime
        .insert_prepared_wayland_listener(path.clone(), listener, instance)
        .expect("listen on the launch's socket");
    let mut confined = session.connect_from_another_process_to(&path, None);
    confined.create_window(&mut session, "Confined", (320, 240), None);
    assert_eq!(
        launch_of(&session, "Confined"),
        Some(instance),
        "a connection on the launch's own socket was not the launch's"
    );
}
