//! Where a chat worktree stands against its branch, and what taking the chat
//! up again does about it.

use super::chat_branch::{chat_head_departure, return_chat_checkouts};
use super::lifecycle_tests::helpers::*;
use super::*;
use crate::test_git::{commit_file_at, git_dir_abs, git_head, git_in, git_symbolic_head};
use crate::tests_prelude::*;

#[test]
fn a_restart_takes_a_chat_up_on_its_own_side_branch_and_leaves_its_work_there() {
    let (_temporary, repository, created) = create_workspace(81);
    let side = format!("mutator/{}/guard-lift", created.identity);
    git_in(&created.path, &["checkout", "-q", "-b", &side]);
    let side_tip = commit_file_at(&created.path, "side.txt", "side.txt\n", "side.txt");

    let attached =
        attach_workspace(&repository, &created).expect("the chat's own side branch starts");
    assert_eq!(
        attached, created,
        "the chat runs in the checkout it recorded"
    );

    // The side branch is ahead of the chat's branch, so going back would
    // move files under the agent: the worktree stays where it stands.
    let departures = return_chat_checkouts(&attached).unwrap();
    assert_eq!(departures.len(), 1, "{departures:?}");
    let departure = &departures[0];
    assert_eq!(departure.current.as_deref(), Some(side.as_str()));
    assert_eq!(departure.head_oid, side_tip);
    assert!(!departure.foreign && !departure.returned);
    assert_eq!(
        git_symbolic_head(&created.path).as_deref(),
        Some(side.as_str())
    );
    assert_eq!(git_head(&created.path), side_tip);

    let sentence = departure.sentence();
    assert!(
        sentence.contains(&format!("is on branch {side}"))
            && sentence.contains(&format!("not on the chat's branch {}", created.branch)),
        "the notice names both branches: {sentence}"
    );
    assert!(sentence.contains("git commit-tree"), "{sentence}");

    // Gates measure the chat's branch, so they refuse while it stands there.
    let refusal = crate::require_chat_checkouts_on_branch(&attached)
        .unwrap_err()
        .to_string();
    assert!(refusal.starts_with("This gate did not start."), "{refusal}");
    assert!(refusal.contains(&side), "{refusal}");
}

#[test]
fn a_side_branch_at_the_chat_branchs_tip_goes_back_without_touching_a_file() {
    let (_temporary, repository, created) = create_workspace(82);
    let tip = commit_file_at(&created.path, "work.txt", "work.txt\n", "work.txt");
    let side = format!("mutator/{}/look", created.identity);
    git_in(&created.path, &["checkout", "-q", "-b", &side]);
    write_file(created.path.join("work.txt"), "edited\n");

    let attached = attach_workspace(&repository, &created).unwrap();
    let departures = return_chat_checkouts(&attached).unwrap();
    assert_eq!(departures.len(), 1, "{departures:?}");
    assert!(departures[0].returned, "{departures:?}");
    assert_eq!(
        git_symbolic_head(&created.path).as_deref(),
        Some(created.branch.as_str())
    );
    assert_eq!(git_head(&created.path), tip);
    assert_eq!(
        fs::read_to_string(created.path.join("work.txt")).unwrap(),
        "edited\n"
    );
    assert_eq!(
        git_in(&created.path, &["rev-parse", &side]),
        tip,
        "the side branch is left where it was"
    );
    let sentence = departures[0].sentence();
    assert!(
        sentence.contains("put the worktree back on") && sentence.contains(&side),
        "{sentence}"
    );
    assert!(
        return_chat_checkouts(&attached).unwrap().is_empty(),
        "once back, nothing more is reported"
    );
}

#[test]
fn a_detached_head_starts_and_goes_back_only_when_nothing_is_under_way() {
    let (_temporary, repository, created) = create_workspace(83);
    let tip = git_head(&created.path);
    git_in(&created.path, &["checkout", "-q", "--detach"]);
    // A merge or rebase in progress keeps HEAD where Git put it.
    let marker = git_dir_abs(&created.path).join("MERGE_HEAD");
    write_file(&marker, format!("{tip}\n"));

    let attached = attach_workspace(&repository, &created).expect("a detached HEAD starts");
    let departures = return_chat_checkouts(&attached).unwrap();
    assert_eq!(departures.len(), 1, "{departures:?}");
    assert_eq!(departures[0].current, None);
    assert!(!departures[0].returned, "{departures:?}");
    assert_eq!(git_symbolic_head(&created.path), None);
    assert!(
        departures[0]
            .sentence()
            .contains(&format!("a detached HEAD at {}", crate::short_oid(&tip))),
        "{}",
        departures[0].sentence()
    );

    fs::remove_file(&marker).unwrap();
    let departures = return_chat_checkouts(&attached).unwrap();
    assert!(departures[0].returned, "{departures:?}");
    assert_eq!(
        git_symbolic_head(&created.path).as_deref(),
        Some(created.branch.as_str())
    );
}

#[test]
fn a_branch_outside_the_chats_namespace_is_still_refused() {
    let (_temporary, repository, created) = create_workspace(84);
    let other = ChatWorkspace::create(&repository, 85).unwrap();
    // Another chat's namespace, and a name that only starts like this chat's.
    for foreign in [
        format!("mutator/{}/side", other.identity),
        format!("mutator/{}x/side", created.identity),
    ] {
        git_in(&created.path, &["checkout", "-q", "-b", &foreign]);
        let refused = attach_workspace(&repository, &created).unwrap_err();
        assert_eq!(
            refused.downcast_ref::<crate::ChatStartupRefusalReason>(),
            Some(&crate::ChatStartupRefusalReason::WorkspaceMoved),
            "{refused:#}"
        );
        assert!(
            refused
                .to_string()
                .contains(&format!("is on branch {foreign}")),
            "{refused:#}"
        );
        // A running chat that went there is told, in words that say a restart
        // will not take it up.
        let departure = chat_head_departure(
            &crate::chat_git_for_test(&created.path),
            SEEDDESK_REPOSITORY_NAME,
            &created.identity,
            &created.branch,
        )
        .unwrap()
        .unwrap();
        assert!(departure.foreign);
        assert!(
            departure
                .sentence()
                .contains("a SeedDesk restart cannot take"),
            "{}",
            departure.sentence()
        );
        git_in(&created.path, &["checkout", "-q", &created.branch]);
    }
    assert!(attach_workspace(&repository, &created).is_ok());
    assert!(crate::require_chat_checkouts_on_branch(&created).is_ok());
}

#[test]
fn a_workspace_chat_on_its_own_side_branch_opens_again() {
    let (_temporary, host, _chat) = test_hosted_single_chat_in_workspace(86);
    let workspace = host.session.workspace.clone();
    let store = host.session.ownership.store.clone();
    let header = crate::open_chat_log(&store.log_path(&workspace.identity))
        .unwrap()
        .unwrap()
        .header;
    let side = format!("mutator/{}/side", workspace.identity);
    git_in(&workspace.path, &["checkout", "-q", "-b", &side]);
    commit_file_at(&workspace.path, "side.txt", "side.txt\n", "side.txt");
    drop(host);

    let reopened = ChatWorkspace::open_stored_directory(&store, &workspace.canonical_root, &header)
        .expect("the workspace chat's own side branch opens");
    let departures = crate::chat_checkout_departures(&reopened).unwrap();
    assert_eq!(departures.len(), 1, "{departures:?}");
    assert_eq!(departures[0].current.as_deref(), Some(side.as_str()));

    git_in(&workspace.path, &["checkout", "-q", "-b", "elsewhere"]);
    let refused = ChatWorkspace::open_stored_directory(&store, &workspace.canonical_root, &header)
        .unwrap_err();
    assert_eq!(
        refused.downcast_ref::<crate::ChatStartupRefusalReason>(),
        Some(&crate::ChatStartupRefusalReason::WorkspaceMoved),
        "{refused:#}"
    );
}
