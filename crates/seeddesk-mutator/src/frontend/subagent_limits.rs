use super::*;

impl Mutator {
    /// Choose one of the Settings card's Subagents choices, for every chat
    /// the card stands for whose provider takes a limit. The card stays open,
    /// with the chosen limit filled in, for whatever else it is open for.
    pub(super) fn choose_subagent_limit(&mut self, choice: usize) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        // A card none of whose chats' providers takes a limit has no choices
        // to press.
        if !menu.subagent_choices {
            return;
        }
        let Some(&limit) = crate::SUBAGENT_LIMIT_CHOICES.get(choice) else {
            return;
        };
        for identity in &menu.chats {
            let Some(entry) = self.chats.iter().find(|entry| entry.identity() == identity) else {
                continue;
            };
            // A chat whose provider takes no limit has none to choose, and
            // choosing the limit a chat already has changes nothing, so it
            // asks the agent to pause for nothing either.
            if !crate::subagent_limit_applies(entry.chat.agent)
                || entry.chat.subagent_limit.limit == limit
            {
                continue;
            }
            self.save_subagent_limit(identity.clone(), limit);
        }
        self.frames.invalidate();
    }

    fn save_subagent_limit(&mut self, identity: String, limit: Option<usize>) {
        let store = self.chat_store.clone();
        let target = identity.clone();
        let setting = crate::SubagentLimitSetting { limit };
        let written = setting.clone();
        let queued = self.filesystem(
            format!("subagent-limit:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving subagent limit…",
            ),
            move || store.write_subagent_limit(&target, &written),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                match result {
                    Ok(()) => {
                        window.chats[index].chat.subagent_limit = setting;
                        window.chats[index].chat.bump_sidecar_revision();
                        window.frames.invalidate();
                    }
                    Err(error) => window.report_chat_failure(
                        index,
                        format!("Could not save the subagent limit: {error:#}"),
                    ),
                }
            },
        );
        self.disk_error(queued);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::headless::HeadlessMutator;

    #[test]
    fn header_selection_saves_only_its_chat_and_menu_tracks_identity() {
        seeddesk_test_seal::seal_test!();
        let mut window = HeadlessMutator::open();
        let first = "11111111111111111111111111111111";
        let second = "22222222222222222222222222222222";
        let index = window.store_chat(first);
        let other = window.store_chat(second);
        window.mutator.active_chat = Some(index);
        window.mutator.open_chat_settings_menu();
        let menu = window.mutator.active_chat_settings_menu().unwrap();
        let rows =
            crate::chat_settings_menu_layout(&menu, window.mutator.width, window.mutator.height)
                .subagent_chips;
        let choice = crate::SUBAGENT_LIMIT_CHOICES
            .iter()
            .position(|n| *n == Some(20))
            .unwrap();
        window.click_area(rows[choice].1);
        window.settle_filesystem();
        assert_eq!(
            window
                .mutator
                .chat_store
                .read_subagent_limit(first)
                .unwrap()
                .limit,
            Some(20)
        );
        assert_eq!(
            window
                .mutator
                .chat_store
                .read_subagent_limit(second)
                .unwrap()
                .limit,
            None
        );
        assert_eq!(
            window.mutator.chats[index].chat.subagent_limit.limit,
            Some(20)
        );
        window.mutator.open_chat_settings_menu();
        window.mutator.active_chat = Some(other);
        window.mutator.choose_subagent_limit(choice);
        window.settle_filesystem();
        assert_eq!(
            window
                .mutator
                .chat_store
                .read_subagent_limit(second)
                .unwrap()
                .limit,
            None
        );
        // Every chat offers the Settings card; only a chat whose provider
        // takes a limit offers the Subagents choices on it.
        window.mutator.open_chat_settings_menu();
        let choices = |window: &HeadlessMutator| {
            assert!(window.mutator.chat_settings_is_offered());
            window
                .mutator
                .active_chat_settings_menu()
                .unwrap()
                .subagent_choices
        };
        window.mutator.chats[other].chat.agent = ChatAgent::chosen(AgentModel::ClaudeOpus);
        assert!(choices(&window));
        for unsupported in [AgentModel::GeminiNeon, AgentModel::CursorGrok] {
            window.mutator.chats[other].chat.agent = ChatAgent::chosen(unsupported);
            assert!(!choices(&window));
            window.mutator.choose_subagent_limit(choice);
            window.settle_filesystem();
            assert_eq!(
                window
                    .mutator
                    .chat_store
                    .read_subagent_limit(second)
                    .unwrap()
                    .limit,
                None,
                "{} takes no subagent limit",
                unsupported.backend_label(),
            );
        }
        window.mutator.chats[other].chat.agent = ChatAgent::Mixed;
        assert!(choices(&window));
    }
}
