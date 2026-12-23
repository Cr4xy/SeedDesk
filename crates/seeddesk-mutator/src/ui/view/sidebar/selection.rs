use super::*;

/// Selection action for a left press from modifiers: Plain selects only target; Toggle adds/removes
/// target; Range selects anchor..=target; AddRange unions anchor..=target with existing selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatRowPress {
    Plain,
    Toggle,
    Range,
    AddRange,
}

impl ChatRowPress {
    pub(crate) fn from_modifiers(ctrl: bool, shift: bool) -> Self {
        match (ctrl, shift) {
            (false, false) => ChatRowPress::Plain,
            (true, false) => ChatRowPress::Toggle,
            (false, true) => ChatRowPress::Range,
            (true, true) => ChatRowPress::AddRange,
        }
    }
}

/// Selected chat identities and Shift-range anchor; stored by ID rather than index because the
/// shared store reorders the list. Order-sensitive callers re-sort against the current listed
/// order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChatSelection {
    pub(crate) chats: Vec<String>,
    pub(crate) anchor: Option<String>,
}

impl ChatSelection {
    pub(crate) fn is_multiple(&self) -> bool {
        self.chats.len() > 1
    }

    pub(crate) fn contains(&self, identity: &str) -> bool {
        self.chats.iter().any(|chat| chat == identity)
    }
}

/// Computes selection after a press; never produces an empty selection (Ctrl on the sole chat keeps
/// it so the open chat isn't closed), and resets to pressed if anchor is absent from listed.
pub(crate) fn chat_selection_after_press(
    listed: &[&str],
    selected: &[String],
    anchor: Option<&str>,
    pressed: &str,
    press: ChatRowPress,
) -> ChatSelection {
    let run = |anchor: Option<&str>| -> Vec<String> {
        let to = listed.iter().position(|&chat| chat == pressed);
        let from = anchor.and_then(|anchor| listed.iter().position(|&chat| chat == anchor));
        match (from, to) {
            (Some(from), Some(to)) => listed[from.min(to)..=from.max(to)]
                .iter()
                .map(|&chat| chat.to_owned())
                .collect(),
            _ => vec![pressed.to_owned()],
        }
    };
    let (chats, anchor) = match press {
        ChatRowPress::Plain => (vec![pressed.to_owned()], Some(pressed.to_owned())),
        ChatRowPress::Toggle => {
            let mut chats = selected.to_vec();
            if let Some(position) = chats.iter().position(|chat| chat == pressed) {
                if chats.len() > 1 {
                    chats.remove(position);
                }
            } else {
                chats.push(pressed.to_owned());
            }
            (chats, Some(pressed.to_owned()))
        }
        ChatRowPress::Range => {
            let anchor = anchor
                .filter(|anchor| listed.contains(anchor))
                .unwrap_or(pressed);
            (run(Some(anchor)), Some(anchor.to_owned()))
        }
        ChatRowPress::AddRange => {
            let anchor = anchor
                .filter(|anchor| listed.contains(anchor))
                .unwrap_or(pressed);
            let mut chats = selected.to_vec();
            for chat in run(Some(anchor)) {
                if !chats.contains(&chat) {
                    chats.push(chat);
                }
            }
            (chats, Some(anchor.to_owned()))
        }
    };
    ChatSelection {
        chats: in_listed_order(listed, chats),
        anchor,
    }
}

/// `chats` in the order the sidebar lists them, with every chat the list
/// does not show after them in the order they already had.
pub(crate) fn in_listed_order(listed: &[&str], mut chats: Vec<String>) -> Vec<String> {
    chats.sort_by_key(|chat| {
        listed
            .iter()
            .position(|&listed| listed == chat)
            .unwrap_or(usize::MAX)
    });
    chats.dedup();
    chats
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChatMenuState<'a> {
    pub(crate) mixed: bool,
    pub(crate) excused: bool,
    pub(crate) high_priority: bool,
    pub(crate) side_queue: bool,
    pub(crate) auto_merge: bool,
    pub(crate) keep_worktree: bool,
    pub(crate) done: bool,
    pub(crate) group: Option<&'a str>,
}

/// Multi-chat context menu: Duplicate/BrowseAsAgent stay disabled (bulk forking is
/// expensive/error-prone). Mixed-chat conversion shows if any isn't mixed; two-state rows target
/// the ordinary state on disagreement so one click never flips a chat into a mode while taking
/// another out.
pub(crate) fn multi_chat_menu_items(states: &[ChatMenuState<'_>]) -> Vec<ChatMenuItem> {
    let any = |flag: fn(&ChatMenuState<'_>) -> bool| states.iter().any(flag);
    let mut items = vec![ChatMenuItem::Duplicate, ChatMenuItem::BrowseAsAgent];
    if states.iter().any(|state| !state.mixed) {
        items.push(ChatMenuItem::ToMixed);
    }
    items.extend(MergeSource::ALL.map(ChatMenuItem::Merge));
    items.extend(chat_group_menu_item(
        &states.iter().map(|state| state.group).collect::<Vec<_>>(),
    ));
    items.push(ChatMenuItem::Priority(!any(|state| state.high_priority)));
    items.push(ChatMenuItem::Queue(!any(|state| state.side_queue)));
    items.push(ChatMenuItem::AutoMerge(!any(|state| state.auto_merge)));
    items.push(ChatMenuItem::KeepWorktree(!any(|state| {
        state.keep_worktree
    })));
    items.push(ChatMenuItem::Done(!any(|state| state.done)));
    items.push(if any(|state| state.excused) {
        ChatMenuItem::Count
    } else {
        ChatMenuItem::Excuse
    });
    items
}

/// The menu's archive row for the chats it acts on: back out of the archive only when every one
/// of them is in it.
pub(crate) fn archive_menu_item(archived: impl IntoIterator<Item = bool>) -> ChatMenuItem {
    ChatMenuItem::Archive(!archived.into_iter().all(|archived| archived))
}

pub(crate) fn multi_chat_menu_disabled() -> Vec<ChatMenuItem> {
    vec![ChatMenuItem::Duplicate, ChatMenuItem::BrowseAsAgent]
}

/// 1 chat: Ungroup if in a group (leaves fan-out), else None. Multiple chats: Group if at most 1
/// distinct group is present and at least one chat is ungrouped; Ungroup if all share one group or
/// span >1.
pub(crate) fn chat_group_menu_item(groups: &[Option<&str>]) -> Option<ChatMenuItem> {
    let mut distinct: Vec<&str> = groups.iter().flatten().copied().collect();
    distinct.sort_unstable();
    distinct.dedup();
    let outside = groups.iter().any(Option::is_none);
    match (groups.len(), distinct.len()) {
        (0, _) => None,
        (1, 0) => None,
        (1, _) => Some(ChatMenuItem::Ungroup),
        (_, 0) => Some(ChatMenuItem::Group),
        (_, 1) if outside => Some(ChatMenuItem::Group),
        _ => Some(ChatMenuItem::Ungroup),
    }
}

pub(crate) fn chat_group_to_join<'a>(groups: &[Option<&'a str>]) -> Option<&'a str> {
    groups.iter().flatten().copied().next()
}

/// Returns a list permutation keeping grouped members contiguous: existing groups stay in place
/// with joiners appended after their last member; new groups anchor at their first member. Expects
/// groups to already name group for members.
pub(crate) fn grouped_chat_order(
    groups: &[Option<&str>],
    members: &[usize],
    group: &str,
    existing: bool,
) -> Vec<usize> {
    let joining: Vec<usize> = (0..groups.len())
        .filter(|position| members.contains(position))
        .collect();
    let block_end = if existing {
        (0..groups.len())
            .rev()
            .find(|&position| groups[position] == Some(group) && !joining.contains(&position))
    } else {
        None
    };
    let mut order: Vec<usize> = Vec::with_capacity(groups.len());
    match block_end {
        Some(end) => {
            for position in 0..groups.len() {
                if joining.contains(&position) {
                    continue;
                }
                order.push(position);
                if position == end {
                    order.extend(joining.iter().copied());
                }
            }
        }
        None => {
            let first = joining.first().copied();
            for position in 0..groups.len() {
                if Some(position) == first {
                    order.extend(joining.iter().copied());
                } else if !joining.contains(&position) {
                    order.push(position);
                }
            }
        }
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(chats: &[&str]) -> Vec<String> {
        chats.iter().map(|&chat| chat.to_owned()).collect()
    }

    const LISTED: [&str; 5] = ["a", "b", "c", "d", "e"];

    #[test]
    fn a_plain_press_selects_only_the_pressed_chat_and_anchors_there() {
        let selection = chat_selection_after_press(
            &LISTED,
            &owned(&["a", "c"]),
            Some("a"),
            "d",
            ChatRowPress::Plain,
        );
        assert_eq!(selection.chats, owned(&["d"]));
        assert_eq!(selection.anchor.as_deref(), Some("d"));
        assert!(!selection.is_multiple());
    }

    #[test]
    fn control_toggles_one_chat_and_never_empties_the_selection() {
        let added = chat_selection_after_press(
            &LISTED,
            &owned(&["d"]),
            Some("d"),
            "b",
            ChatRowPress::Toggle,
        );
        assert_eq!(added.chats, owned(&["b", "d"]), "kept in listed order");
        assert_eq!(added.anchor.as_deref(), Some("b"));
        assert!(added.is_multiple());
        let removed =
            chat_selection_after_press(&LISTED, &added.chats, Some("b"), "d", ChatRowPress::Toggle);
        assert_eq!(removed.chats, owned(&["b"]));
        let kept = chat_selection_after_press(
            &LISTED,
            &owned(&["b"]),
            Some("b"),
            "b",
            ChatRowPress::Toggle,
        );
        assert_eq!(
            kept.chats,
            owned(&["b"]),
            "the only selected chat stays selected"
        );
    }

    #[test]
    fn shift_selects_the_run_from_the_anchor_in_either_direction() {
        let down = chat_selection_after_press(
            &LISTED,
            &owned(&["b"]),
            Some("b"),
            "d",
            ChatRowPress::Range,
        );
        assert_eq!(down.chats, owned(&["b", "c", "d"]));
        assert_eq!(down.anchor.as_deref(), Some("b"), "a run keeps its anchor");
        let up =
            chat_selection_after_press(&LISTED, &down.chats, Some("b"), "a", ChatRowPress::Range);
        assert_eq!(
            up.chats,
            owned(&["a", "b"]),
            "a new run replaces the old one"
        );
        let lost = chat_selection_after_press(
            &LISTED,
            &owned(&["x"]),
            Some("x"),
            "c",
            ChatRowPress::Range,
        );
        assert_eq!(
            lost.chats,
            owned(&["c"]),
            "an anchor off the list starts at the press"
        );
        assert_eq!(lost.anchor.as_deref(), Some("c"));
    }

    #[test]
    fn control_shift_adds_the_run_to_what_is_selected() {
        let selection = chat_selection_after_press(
            &LISTED,
            &owned(&["a", "d"]),
            Some("d"),
            "e",
            ChatRowPress::AddRange,
        );
        assert_eq!(selection.chats, owned(&["a", "d", "e"]));
        assert_eq!(selection.anchor.as_deref(), Some("d"));
    }

    #[test]
    fn modifiers_name_the_press() {
        assert_eq!(
            ChatRowPress::from_modifiers(false, false),
            ChatRowPress::Plain
        );
        assert_eq!(
            ChatRowPress::from_modifiers(true, false),
            ChatRowPress::Toggle
        );
        assert_eq!(
            ChatRowPress::from_modifiers(false, true),
            ChatRowPress::Range
        );
        assert_eq!(
            ChatRowPress::from_modifiers(true, true),
            ChatRowPress::AddRange
        );
    }

    #[test]
    fn group_and_ungroup_are_offered_by_the_groups_the_chats_stand_in() {
        assert_eq!(
            chat_group_menu_item(&[None]),
            None,
            "one chat is never a group"
        );
        assert_eq!(
            chat_group_menu_item(&[Some("g")]),
            Some(ChatMenuItem::Ungroup)
        );
        assert_eq!(
            chat_group_menu_item(&[None, None]),
            Some(ChatMenuItem::Group)
        );
        assert_eq!(
            chat_group_menu_item(&[Some("g"), None]),
            Some(ChatMenuItem::Group),
            "the chats outside the one group join it"
        );
        assert_eq!(
            chat_group_menu_item(&[Some("g"), Some("g")]),
            Some(ChatMenuItem::Ungroup)
        );
        assert_eq!(
            chat_group_menu_item(&[Some("g"), Some("h")]),
            Some(ChatMenuItem::Ungroup)
        );
        assert_eq!(
            chat_group_menu_item(&[Some("g"), Some("h"), None]),
            Some(ChatMenuItem::Ungroup),
            "two groups are ungrouped whatever else is selected"
        );
        assert_eq!(chat_group_to_join(&[None, Some("g"), None]), Some("g"));
        assert_eq!(chat_group_to_join(&[None, None]), None);
    }

    fn state(flags: [bool; 7]) -> ChatMenuState<'static> {
        ChatMenuState {
            mixed: flags[0],
            excused: flags[1],
            high_priority: flags[2],
            side_queue: flags[3],
            auto_merge: flags[4],
            keep_worktree: flags[5],
            done: flags[6],
            group: None,
        }
    }

    #[test]
    fn a_shared_state_is_left_and_a_mixed_one_returns_to_the_ordinary() {
        let marked = state([true, true, true, true, true, true, true]);
        let ordinary = state([false, false, false, false, false, false, false]);
        let items = multi_chat_menu_items(&[marked, marked]);
        assert!(
            !items.contains(&ChatMenuItem::ToMixed),
            "every chat is mixed already"
        );
        for item in [
            ChatMenuItem::Priority(false),
            ChatMenuItem::Queue(false),
            ChatMenuItem::AutoMerge(false),
            ChatMenuItem::KeepWorktree(false),
            ChatMenuItem::Done(false),
            ChatMenuItem::Count,
        ] {
            assert!(items.contains(&item), "{item:?}");
        }
        let items = multi_chat_menu_items(&[ordinary, ordinary]);
        assert!(items.contains(&ChatMenuItem::ToMixed));
        for item in [
            ChatMenuItem::Priority(true),
            ChatMenuItem::Queue(true),
            ChatMenuItem::AutoMerge(true),
            ChatMenuItem::KeepWorktree(true),
            ChatMenuItem::Done(true),
            ChatMenuItem::Excuse,
        ] {
            assert!(items.contains(&item), "{item:?}");
        }
        let items = multi_chat_menu_items(&[marked, ordinary]);
        assert!(
            items.contains(&ChatMenuItem::ToMixed),
            "one chat is not mixed yet"
        );
        for item in [
            ChatMenuItem::Priority(false),
            ChatMenuItem::Queue(false),
            ChatMenuItem::AutoMerge(false),
            ChatMenuItem::KeepWorktree(false),
            ChatMenuItem::Done(false),
            ChatMenuItem::Count,
        ] {
            assert!(items.contains(&item), "the ordinary state wins: {item:?}");
        }
        assert_eq!(items.first(), Some(&ChatMenuItem::Duplicate));
        assert!(multi_chat_menu_disabled().contains(&ChatMenuItem::Duplicate));
        assert_eq!(
            &items[items.len() - 6..],
            &[
                ChatMenuItem::Priority(false),
                ChatMenuItem::Queue(false),
                ChatMenuItem::AutoMerge(false),
                ChatMenuItem::KeepWorktree(false),
                ChatMenuItem::Done(false),
                ChatMenuItem::Count,
            ],
            "the six toggles stay the menu's last rows"
        );
        assert!(items.contains(&ChatMenuItem::Group));
    }

    #[test]
    fn grouping_snaps_the_members_together_where_the_group_stands() {
        let groups = [None, Some("n"), None, Some("n"), None];
        assert_eq!(
            grouped_chat_order(&groups, &[1, 3], "n", false),
            vec![0, 1, 3, 2, 4]
        );
        let groups = [Some("g"), Some("g"), None, None, Some("g")];
        assert_eq!(
            grouped_chat_order(&groups, &[4], "g", true),
            vec![0, 1, 4, 2, 3]
        );
        let groups = [Some("g"), None, Some("g"), Some("g")];
        assert_eq!(
            grouped_chat_order(&groups, &[0], "g", true),
            vec![1, 2, 3, 0]
        );
        let groups = [None, Some("g"), Some("g")];
        assert_eq!(grouped_chat_order(&groups, &[2], "g", true), vec![0, 1, 2]);
    }
}
