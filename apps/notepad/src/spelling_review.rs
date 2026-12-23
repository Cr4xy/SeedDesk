//! Requested spelling review for one exact editable document.
use super::*;
use crate::spelling::{DictionaryProvider, Issue, ReviewState, SpellingError, SuggestionState};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Origin {
    id: String,
    version: crate::document::Version,
}

impl App {
    /// Review one deliberate UTF8 byte scope. Empty scopes stay empty; callers
    /// choose 0..len explicitly for the whole editable draft.
    pub fn review_spelling(&mut self, scope: Range<usize>) -> bool {
        self.review_spelling_with(scope, Arc::new(crate::spelling::embedded_dictionary))
    }
    pub(super) fn review_spelling_with(
        &mut self,
        scope: Range<usize>,
        dictionary: DictionaryProvider,
    ) -> bool {
        if self.editing_blocked() {
            return false;
        }
        if self.active_tab().is_some_and(|tab| {
            self.authoring
                .pending_edits(&tab.record.id, tab.authoring_request)
        }) {
            self.report(crate::messages::notice("A text command is still running. Wait for its result or cancel it before starting another command.", &[]));
            return false;
        }
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let origin = Origin {
            id: tab.record.id.clone(),
            version: tab.document.version(),
        };
        let text = Arc::from(tab.document.text());
        match self.spelling.begin(origin.version, text, scope, dictionary) {
            Ok(()) => {
                self.spelling_origin = Some(origin);
                self.redraw = true;
                true
            }
            Err(_) => {
                self.report_trouble(crate::messages::notice(
                    "The chosen text scope is no longer valid for this operation.",
                    &[],
                ));
                false
            }
        }
    }
    pub fn spelling_state(&self) -> &ReviewState {
        self.spelling.state()
    }
    pub fn spelling_scope(&self) -> Option<Range<usize>> {
        self.spelling.scope()
    }
    pub fn spelling_suggestions(&self) -> &SuggestionState {
        self.spelling.suggestions()
    }
    pub fn spelling_failure_notice(&self) -> Option<crate::messages::Notice> {
        use crate::spelling::{DictionaryError, SpellingFailure};
        let ReviewState::Failed(failure) = self.spelling.state() else {
            return None;
        };
        Some(match failure {
            SpellingFailure::Dictionary(DictionaryError::Empty) => {
                crate::messages::notice("The English spelling dictionary is empty.", &[])
            }
            SpellingFailure::Dictionary(DictionaryError::InvalidLine { line }) => {
                crate::messages::notice(
                    "The English spelling dictionary has an invalid entry on line {line}.",
                    &[("line", &seeddesk_app_services::regional::integer(*line))],
                )
            }
            SpellingFailure::Worker(error) => crate::messages::detail(
                "The spelling review worker stopped before finishing.",
                &[],
                error.clone(),
            ),
        })
    }

    /// No personal dictionary or recurring review survives closing the panel.
    pub fn cancel_spelling(&mut self) {
        self.spelling.cancel();
        self.spelling_origin = None;
        self.redraw = true;
    }
    fn spelling_live_version(&self) -> Option<crate::document::Version> {
        let origin = self.spelling_origin.as_ref()?;
        let tab = self.active_tab()?;
        (tab.record.id == origin.id
            && tab.document.version() == origin.version
            && tab.content_state == ContentState::Ready
            && !tab.rendering()
            && tab
                .comparison
                .as_ref()
                .is_none_or(|comparison| !comparison.reference_focus)
            && !self.local_note_deletion_blocks(&origin.id))
        .then_some(origin.version)
    }
    pub(super) fn poll_spelling(&mut self) {
        if self.spelling_origin.is_some() && self.spelling_live_version().is_none() {
            self.cancel_spelling();
        }
        // Poll even when closed to drop retired workers' dictionary and snapshot receivers.
        if let Some(version) = self.active_tab().map(|tab| tab.document.version()) {
            self.redraw |= self.spelling.poll(version);
        }
    }
    fn spelling_action_result(&mut self, result: Result<(), SpellingError>) -> bool {
        match result {
            Ok(()) => {
                self.redraw = true;
                true
            }
            Err(SpellingError::InvalidReplacement) => {
                self.report_trouble(crate::messages::notice(
                    "Type a replacement on one line that differs from the word.",
                    &[],
                ));
                false
            }
            Err(_) => {
                self.report_trouble(crate::messages::notice(
                    "Spelling review is no longer current. Start it again for this draft.",
                    &[],
                ));
                false
            }
        }
    }
    fn run_live_spelling(
        &mut self,
        action: impl FnOnce(
            &mut crate::spelling::Spelling,
            crate::document::Version,
        ) -> Result<(), SpellingError>,
    ) -> bool {
        let Some(version) = self.spelling_live_version() else {
            self.cancel_spelling();
            return false;
        };
        let result = action(&mut self.spelling, version);
        self.spelling_action_result(result)
    }
    pub fn spelling_next(&mut self, issue: &Issue) -> bool {
        self.run_live_spelling(|spelling, version| spelling.next(version, issue))
    }
    pub fn spelling_ignore(&mut self, issue: &Issue) -> bool {
        self.run_live_spelling(|spelling, version| spelling.ignore(version, issue))
    }
    pub fn spelling_request_suggestions(&mut self, issue: &Issue) -> bool {
        self.run_live_spelling(|spelling, version| spelling.request_suggestions(version, issue))
    }
    /// Put one checked grouped Undo edit in place of the exact current issue and go on to the next
    /// unknown word. A stale/closed/replaced target never receives the correction.
    pub fn spelling_correct(&mut self, issue: &Issue, replacement: &str) -> bool {
        let Some(version) = self.spelling_live_version() else {
            self.cancel_spelling();
            return false;
        };
        if self.editing_blocked() {
            return false;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return false;
        };
        let plan = match self
            .spelling
            .correction(version, tab.document.text(), issue, replacement)
        {
            Ok(plan) => plan,
            Err(error) => return self.spelling_action_result(Err(error)),
        };
        let tab = self.active_tab_mut().expect("validated spelling document");
        let Ok(affected) = tab.document.apply_authoring(version, plan) else {
            self.cancel_spelling();
            self.report_trouble(crate::messages::notice(
                "The spelling correction could not be applied. Your draft was kept.",
                &[],
            ));
            return false;
        };
        if affected != 0 {
            tab.touched(Instant::now());
        }
        let version = tab.document.version();
        let text = Arc::from(tab.document.text());
        self.spelling
            .corrected(issue, replacement.len(), version, text);
        if let Some(origin) = &mut self.spelling_origin {
            origin.version = version;
        }
        self.after_edit();
        self.report(if affected == 0 {
            crate::messages::notice("The spelling correction left the text unchanged.", &[])
        } else {
            crate::messages::notice(
                "Applied the spelling correction. Undo restores the previous text.",
                &[],
            )
        });
        true
    }

    /// Select an unknown word in the editor, as Find selects a match, and bring it into view
    /// above the middle, where the panel stands. The review keeps its own scope and nothing is
    /// edited, so neither it nor Undo notices.
    pub(crate) fn show_spelling_issue(&mut self, range: Range<usize>) {
        self.cancel_composition();
        self.forget_caret_geometry();
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.document.select_range(range.clone());
        self.fit_rows(self.viewport_columns);
        let row = self.tabs[self.active].row_of(range.start);
        self.show_row_below_top(row, 6);
        self.show_selection();
    }

    /// Nothing unknown is left: the panel goes, and a review of a selection leaves that selection
    /// as it found it, corrections included.
    pub(crate) fn finish_spelling_review(&mut self, reselect: bool) {
        let scope = self.spelling_scope().filter(|_| reselect);
        self.cancel_spelling();
        if let (Some(range), Some(tab)) = (scope, self.tabs.get_mut(self.active)) {
            tab.document.select_range(range);
        }
        self.report(crate::messages::notice(
            "English spelling review complete",
            &[],
        ));
    }

    /// A press on what the panel showed before never answers for what it shows now.
    pub(crate) fn forget_spelling_press(&mut self, changed: crate::spelling_panel::Changed) {
        use crate::spelling_panel::{Answer, Changed, Part};
        let stale = match self.buttons.armed() {
            Some(Control::Spelling(Part::Answer(Answer::Cancel))) => false,
            Some(Control::Spelling(Part::Answer(Answer::Ignore | Answer::Next))) => {
                changed == Changed::Issue
            }
            Some(Control::Spelling(_)) => true,
            _ => false,
        };
        if stale {
            self.buttons.cancel();
        }
    }
}

impl App {
    /// Which word the panel asks about, if it asks about one.
    pub(crate) fn spelling_question(&self) -> Option<(Range<usize>, crate::document::Version)> {
        self.spelling_panel.question()
    }
    pub fn spelling_panel_open(&self) -> bool {
        crate::spelling_panel::SpellingPanel::is_open(self.spelling_state())
    }
    pub(super) fn spelling_panel_key(&mut self, key: &KeyPress) {
        if let Some(answer) = key
            .named
            .and_then(|named| self.spelling_panel.key_answer(self.spelling_state(), named))
        {
            self.spelling_answer(answer);
            return;
        }
        if !matches!(
            self.spelling_state(),
            crate::spelling::ReviewState::Issue(_)
        ) {
            return;
        }
        match key.named {
            Some(step @ (Key::Up | Key::Down)) => {
                self.spelling_panel.step_suggestion(step == Key::Down);
                self.redraw = true;
                return;
            }
            // Enter answers or does nothing; it is never typed into the box.
            Some(Key::Enter) => return,
            _ => {}
        }
        self.field_key_press(key, true, |app| Some(&mut app.spelling_panel.replacement));
        self.redraw = true;
    }
}

#[cfg(test)]
impl App {
    /// Take every answer under way, up to the next unknown word with its suggestions.
    pub(crate) fn finish_spelling_for_test(&mut self) {
        while self.spelling.busy() {
            self.step_spelling_for_test();
        }
    }

    /// Take the answer to what is being looked for now and no more.
    pub(crate) fn step_spelling_for_test(&mut self) {
        if let Some(version) = self.active_tab().map(|tab| tab.document.version()) {
            self.spelling.finish_for_test(version);
        }
        self.sync_spelling_panel();
    }
}
