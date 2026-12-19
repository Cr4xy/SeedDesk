use super::*;

impl Mutator {
    /// Groups `identities` under a new group ID or the single existing one; writes disk markers
    /// before mutating the list, then snaps members to the existing group's tail (or first member's
    /// slot) and persists the order.
    pub(super) fn group_chats(&mut self, identities: &[String]) {
        let groups: Vec<Option<String>> = identities
            .iter()
            .map(|identity| {
                self.chats
                    .iter()
                    .find(|entry| entry.identity() == identity)
                    .and_then(|entry| entry.chat.group.clone())
            })
            .collect();
        let named: Vec<Option<&str>> = groups.iter().map(Option::as_deref).collect();
        if chat_group_menu_item(&named) != Some(ChatMenuItem::Group) && identities.len() > 1 {
            // Another window grouped these chats differently while the menu
            // stood open, and grouping them now would move chats out of a
            // group nobody asked to leave.
            self.notice = Some(Notice::navigation_text(
                "notice.those_chats_are_no_longer_in_at_most_one_group_97ac87",
            ));
            self.frames.invalidate();
            return;
        }
        let existing = chat_group_to_join(&named).map(str::to_owned);
        let group = existing
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let joining: Vec<String> = identities
            .iter()
            .zip(&groups)
            .filter(|(_, current)| current.as_deref() != Some(group.as_str()))
            .map(|(identity, _)| identity.clone())
            .collect();
        if joining.is_empty() {
            return;
        }
        let store = self.chat_store.clone();
        let written_group = group.clone();
        let queued = self.filesystem(
            format!("group:{group}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving chat group…"),
            move || {
                joining
                    .into_iter()
                    .map(|identity| {
                        let result = store.write_chat_group(&identity, &written_group);
                        (identity, result)
                    })
                    .collect::<Vec<_>>()
            },
            move |window, results| {
                let mut joined = Vec::new();
                for (identity, result) in results {
                    match result {
                        Ok(()) => {
                            if let Some(entry) = window
                                .chats
                                .iter_mut()
                                .find(|entry| entry.identity() == identity)
                            {
                                entry.chat.group = Some(group.clone());
                                entry.chat.bump_sidecar_revision();
                                joined.push(identity);
                            }
                        }
                        Err(error) => {
                            window.notice = Some(Notice::navigation_detail(
                                "notice.could_not_put_a_chat_into_the_group_51bbf4",
                                format!("{error:#}"),
                            ));
                        }
                    }
                }
                let _ = diagnostic_line(format!(
                    "mutator_chats_grouped group={group} joined={} existing={}\n",
                    joined.len(),
                    existing.is_some()
                ));
                window.snap_chat_group(&group, &joined, existing.is_some());
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    fn snap_chat_group(&mut self, group: &str, joined: &[String], existing: bool) {
        if joined.is_empty() {
            return;
        }
        self.rearrange_chats(|chats| {
            let keys = chat_group_keys(chats);
            let members: Vec<usize> = chats
                .iter()
                .enumerate()
                .filter(|(_, entry)| joined.iter().any(|identity| identity == entry.identity()))
                .map(|(position, _)| position)
                .collect();
            let order = grouped_chat_order(&keys, &members, group, existing);
            let mut taken: Vec<Option<ChatEntry>> = chats.drain(..).map(Some).collect();
            for from in order {
                if let Some(entry) = taken.get_mut(from).and_then(Option::take) {
                    chats.push(entry);
                }
            }
            chats.extend(taken.into_iter().flatten());
            gather_chat_blocks(chats);
        });
        self.store_chat_order();
    }

    /// Removes `identities` (and any leftover singleton member) from their groups, then persists
    /// the current visual order so ungrouped chats do not jump back to stale stored positions.
    pub(super) fn ungroup_chats(&mut self, identities: &[String]) {
        let mut leaving: Vec<String> = identities
            .iter()
            .filter(|identity| {
                self.chats
                    .iter()
                    .any(|entry| entry.identity() == *identity && entry.chat.group.is_some())
            })
            .cloned()
            .collect();
        let groups: BTreeSet<String> = self
            .chats
            .iter()
            .filter(|entry| leaving.iter().any(|identity| identity == entry.identity()))
            .filter_map(|entry| entry.chat.group.clone())
            .collect();
        for group in &groups {
            let remaining: Vec<&str> = self
                .chats
                .iter()
                .filter(|entry| {
                    entry.chat.group.as_deref() == Some(group.as_str())
                        && !entry.chat.deleting
                        && !leaving.iter().any(|identity| identity == entry.identity())
                })
                .map(ChatEntry::identity)
                .collect();
            if let [only] = remaining.as_slice() {
                leaving.push((*only).to_owned());
            }
        }
        if leaving.is_empty() {
            return;
        }
        let store = self.chat_store.clone();
        let queued = self.filesystem(
            format!("ungroup:{}", leaving[0]),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving chat group…"),
            move || {
                leaving
                    .into_iter()
                    .map(|identity| {
                        let result = store.clear_chat_group(&identity);
                        (identity, result)
                    })
                    .collect::<Vec<_>>()
            },
            |window, results| {
                let mut left = 0_usize;
                for (identity, result) in results {
                    match result {
                        Ok(()) => {
                            if let Some(entry) = window
                                .chats
                                .iter_mut()
                                .find(|entry| entry.identity() == identity)
                            {
                                entry.chat.group = None;
                                entry.chat.bump_sidecar_revision();
                                left += 1;
                            }
                        }
                        Err(error) => {
                            window.notice = Some(Notice::navigation_detail(
                                "notice.could_not_take_a_chat_out_of_its_group_83cb49",
                                format!("{error:#}"),
                            ));
                        }
                    }
                }
                let _ = diagnostic_line(format!("mutator_chats_ungrouped left={left}\n"));
                if left > 0 {
                    window.store_chat_order();
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }
}
