use super::*;

#[test]
fn the_guardians_group_is_the_unified_hierarchys_line_and_never_its_root() {
    let root = Path::new("/sys/fs/cgroup");
    assert_eq!(
        own_control_group(
            "0::/user.slice/s.scope/seeddesk/seeddesk-applications/launch-13\n",
            root
        ),
        Some(PathBuf::from(
            "/sys/fs/cgroup/user.slice/s.scope/seeddesk/seeddesk-applications/launch-13"
        ))
    );
    for refused in [
        "0::/\n",
        "1:name=systemd:/a\n",
        "0::/a/../b\n",
        "0::/a//b\n",
        "",
    ] {
        assert_eq!(own_control_group(refused, root), None, "{refused:?}");
    }
}

/// A plain folder stands in for the kernel's group: its member list is
/// made when it is opened for members, as the kernel's exists.
fn opened(seen: &mut Option<Option<Vec<u8>>>) -> impl FnOnce(&Path) -> Option<fs::File> + '_ {
    move |group| {
        *seen = Some(attribute(group, CHAT_GROUP_MARK));
        // The kernel's member list exists with its group; a plain
        // folder's is made here the first time, empty, and kept.
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(group.join("cgroup.procs"))
            .ok()
    }
}

/// A chat's group is marked before anything can enter it; the next host of
/// the same chat takes the group back with what still runs there; a
/// folder of that name nobody marked is never taken for a chat's.
#[test]
fn a_chats_group_is_marked_first_kept_for_its_next_host_and_never_borrowed() {
    let directory = tempfile::tempdir().unwrap();
    let group = directory
        .path()
        .join("chat-0123456789abcdef0123456789abcdef");
    let mut seen = None;
    assert!(chat_group_members_at(&group, opened(&mut seen)).is_some());
    assert_eq!(
        seen,
        Some(Some(AGENT_CHAT.to_vec())),
        "the member list was opened before the mark was set"
    );
    let mut again = None;
    assert!(
        chat_group_members_at(&group, opened(&mut again)).is_some(),
        "the next host of the chat could not take its group back"
    );
    let foreign = directory
        .path()
        .join("chat-ffffffffffffffffffffffffffffffff");
    fs::create_dir(&foreign).unwrap();
    let mut never = None;
    assert!(chat_group_members_at(&foreign, opened(&mut never)).is_none());
    assert_eq!(
        never, None,
        "an unmarked folder was opened as a chat's group"
    );
    assert_eq!(
        attribute(&foreign, CHAT_GROUP_MARK),
        None,
        "an existing folder was marked"
    );
    // Off a cgroup mount no member list exists: nothing is left behind.
    let unopened = directory
        .path()
        .join("chat-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(chat_group_members_at(&unopened, |_| None).is_none());
    assert!(
        !unopened.exists(),
        "a group that could take no member was left behind"
    );
}
