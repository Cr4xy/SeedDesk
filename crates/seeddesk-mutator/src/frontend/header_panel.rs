//! Narrow header (HeaderLayout::collapsed): controls hide behind a compact toggle and open as an
//! overlay panel.
//! Hover holds it open; click/tap or Enter/Space/Down pins it until re-toggle, Escape, or outside
//! press; activating a control closes it unless its card/pick anchors on the panel.

use super::*;

impl Mutator {
    /// Whether the collapsed header panel is open. Modal cards/pickers close the panel, except the
    /// chat settings card which drops from the panel's Settings control and keeps it open.
    pub(crate) fn header_panel_shown(&self) -> bool {
        if HeaderLayout::new(self.sidebar_width, self.width)
            .collapsed
            .is_none()
            || self.vm_screen_window.is_some()
            || self.picker.is_some()
            || self.template_dialog.is_some()
            || self.review_pr.is_some()
            || self.keep_going_dialog.is_some()
            || self.picture_viewer_open()
        {
            return false;
        }
        let reveal = self.header_reveal;
        // The card's own standing is measured against the header this
        // answer lays out, so only whether it was raised is asked here.
        reveal.pinned
            || (reveal.hovered && !reveal.hover_suppressed)
            || (self.chat_settings_menu.is_some() && self.chat_settings_is_offered())
    }

    /// The header as hit testing reads it: a narrow header's controls are
    /// out of reach while its panel is closed.
    pub(crate) fn presented_header(&self) -> HeaderLayout {
        let mut header = HeaderLayout::new(self.sidebar_width, self.width);
        if !header.controls_stand(self.header_panel_shown()) {
            header.fold_controls();
        }
        header
    }

    pub(crate) fn is_folding_header_control(&self, target: ClickTarget) -> bool {
        HeaderLayout::new(self.sidebar_width, self.width)
            .slot_of(target)
            .is_some()
    }

    pub(crate) fn header_toggle_area_now(&self) -> Option<Area> {
        HeaderLayout::new(self.sidebar_width, self.width)
            .collapsed
            .map(|collapsed| self.question_screen_area(collapsed.toggle))
    }

    pub(crate) fn header_panel_area_now(&self) -> Option<Area> {
        HeaderLayout::new(self.sidebar_width, self.width)
            .collapsed
            .map(|collapsed| self.question_screen_area(collapsed.panel))
    }

    /// What a press at `position`, already projected into the header's own
    /// coordinates, does inside the open panel: the control it lands on,
    /// offered exactly as the wide header offers it, or nothing.
    pub(super) fn header_panel_target(
        &self,
        header: &HeaderLayout,
        position: (f64, f64),
    ) -> Option<ClickTarget> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let controlled = !self.content_panel_open();
        if header.point().contains(x, y) {
            return Some(ClickTarget::PointAtWidget);
        }
        if controlled
            && self.active_entry().is_some()
            && self.takeover_is_offered()
            && header.takeover().contains(x, y)
        {
            return Some(ClickTarget::TakeOver);
        }
        if self.vm_control_is_offered() && header.vm().contains(x, y) {
            return Some(ClickTarget::VmControl);
        }
        if self.vm_screen_control_is_offered() && header.watch_vm().contains(x, y) {
            return Some(ClickTarget::WatchVm);
        }
        if self.changes_control_is_offered() && header.changes().contains(x, y) {
            return Some(ClickTarget::OpenChangedFiles);
        }
        if let Some(target) = candidate_advisory_target(
            header,
            position,
            controlled && self.active_candidate_advisory().is_some(),
        ) {
            return Some(target);
        }
        if self.chat_settings_is_offered() && header.settings().contains(x, y) {
            return Some(ClickTarget::ChatSettings);
        }
        if self.picker.is_none() && controlled {
            if let Some(target) = candidate_control_target(
                header,
                position,
                self.active_candidate_action(),
                self.active_blocked_try_reason().is_some(),
            ) {
                return Some(target);
            }
            if self.header_stop_is_offered() && header.stop().contains(x, y) {
                return Some(ClickTarget::StopAgent);
            }
        }
        None
    }

    pub(super) fn collapsed_header_target(
        &self,
        position: (f64, f64),
        measured: &ConversationGeometry,
    ) -> Option<ClickTarget> {
        let header = &measured.header;
        let collapsed = header.collapsed?;
        // The header moves with a page or upper band that scrolls, and its
        // open panel stands over everything below that band's top edge,
        // the message field included, rather than inside the band.
        let (origin, top) = self.header_overlay_shift(measured.viewport);
        if !position.0.is_finite() || !position.1.is_finite() || position.1 < f64::from(top) {
            return None;
        }
        let at = (position.0, position.1 - f64::from(origin));
        if collapsed.toggle.contains(at.0, at.1) {
            return Some(ClickTarget::HeaderActions);
        }
        (self.header_panel_shown() && collapsed.panel.contains(at.0, at.1)).then(|| {
            self.header_panel_target(header, at)
                .unwrap_or(ClickTarget::HeaderActionsPanel)
        })
    }

    /// How far a page or upper band that scrolls has moved the header, and
    /// the top edge of what it shows: where the open panel is drawn from.
    pub(crate) fn header_overlay_shift(&self, viewport: Option<QuestionViewport>) -> (i32, i32) {
        if let Some(layout) = self.content_viewport() {
            return (layout.origin, layout.viewport.y);
        }
        viewport
            .filter(|layout| layout.extra > 0)
            .map_or((0, 0), |layout| (layout.origin, layout.viewport.y))
    }

    /// Whether `target` belongs to a narrow header's compact control or its
    /// panel, which stand over a scrolled band rather than inside it.
    pub(crate) fn is_header_overlay_target(&self, target: ClickTarget) -> bool {
        self.header_toggle_area_now().is_some()
            && (matches!(
                target,
                ClickTarget::HeaderActions | ClickTarget::HeaderActionsPanel
            ) || self.is_folding_header_control(target))
    }

    /// Answer a press on the compact control: pin the panel open, or put a
    /// pinned one away. A panel the pointer alone holds open is pinned by
    /// the press, as a tap that rested there first pins it.
    pub(crate) fn toggle_header_panel(&mut self) {
        if self.header_reveal.pinned {
            self.close_header_panel();
        } else {
            self.header_reveal.pinned = true;
            self.header_reveal.hover_suppressed = false;
            self.invalidate_presentation();
        }
    }

    /// Put the panel away, also under a pointer still resting on it: the
    /// pointer has to leave and come back to open it again.
    pub(crate) fn close_header_panel(&mut self) {
        let shown = self.header_panel_shown();
        self.header_reveal.pinned = false;
        self.header_reveal.hover_suppressed = self.header_reveal.hovered;
        if shown {
            self.invalidate_presentation();
        }
    }

    /// Escape puts a narrow header's open panel away before it means anything
    /// else, once a card dropped from it is gone. `false` when it did not.
    pub(crate) fn escape_header_panel(&mut self) -> bool {
        if self.chat_settings_menu.is_some() || !self.header_panel_shown() {
            return false;
        }
        self.close_header_panel();
        true
    }

    /// Handles panel state before a press executes: closes on panel control presses except
    /// Settings/size-warning (cards drop from them) and Point at (pick may target panel controls);
    /// presses elsewhere unpin it.
    pub(crate) fn header_panel_press(&mut self, target: Option<ClickTarget>) {
        match target {
            Some(ClickTarget::HeaderActions | ClickTarget::HeaderActionsPanel) => {}
            Some(
                ClickTarget::ChatSettings
                | ClickTarget::PointAtWidget
                | ClickTarget::CandidateAdvisory
                | ClickTarget::CandidateAdvisoryCard,
            ) => {}
            Some(target) if self.is_folding_header_control(target) => {
                if self.header_panel_shown() {
                    self.close_header_panel();
                }
            }
            _ => {
                if self.header_reveal.pinned {
                    self.header_reveal.pinned = false;
                    self.invalidate_presentation();
                }
            }
        }
    }

    pub(crate) fn follow_header_panel_pointer(&mut self) {
        let collapsed = HeaderLayout::new(self.sidebar_width, self.width)
            .collapsed
            .is_some();
        let over = collapsed
            && self.pointer_position.is_some_and(|position| {
                self.click_target(position).is_some_and(|target| {
                    matches!(
                        target,
                        ClickTarget::HeaderActions | ClickTarget::HeaderActionsPanel
                    ) || self.is_folding_header_control(target)
                })
            });
        let before = self.header_panel_shown();
        self.header_reveal.hovered = over;
        if !over {
            self.header_reveal.hover_suppressed = false;
        }
        if before != self.header_panel_shown() {
            self.invalidate_presentation();
        }
    }

    /// The keyboard ring walks the panel's controls straight after the
    /// compact control that opened it, whatever stands beside the panel.
    pub(super) fn order_header_panel_ring(
        &self,
        controls: &mut Vec<super::accessibility::ReachableControl>,
    ) {
        let Some(toggle) = controls
            .iter()
            .position(|control| control.target == ClickTarget::HeaderActions)
        else {
            return;
        };
        let (panel, mut rest): (Vec<_>, Vec<_>) = std::mem::take(controls)
            .into_iter()
            .partition(|control| self.is_folding_header_control(control.target));
        let at = rest
            .iter()
            .position(|control| control.target == ClickTarget::HeaderActions)
            .unwrap_or(toggle.min(rest.len()))
            + 1;
        rest.splice(at..at, panel);
        *controls = rest;
    }

    /// Handles panel keys before the ring's own: Down/Right on the compact control opens and enters
    /// the panel; Escape on the control or inside the panel closes it and focuses the control.
    /// Returns true when handled.
    pub(super) fn header_panel_ring_key(&mut self, keysym: Keysym, stood: ClickTarget) -> bool {
        let in_panel = stood == ClickTarget::HeaderActions || self.is_folding_header_control(stood);
        if !in_panel || self.header_toggle_area_now().is_none() {
            return false;
        }
        match keysym {
            Keysym::Down | Keysym::Right
                if stood == ClickTarget::HeaderActions && !self.header_panel_shown() =>
            {
                self.header_reveal.pinned = true;
                self.header_reveal.hover_suppressed = false;
                self.invalidate_presentation();
                let controls = self.ring_controls();
                let next = controls
                    .iter()
                    .position(|control| control.target == ClickTarget::HeaderActions)
                    .map_or(0, |index| index + 1);
                self.stand_ring_on(&controls, next);
                true
            }
            Keysym::Escape if self.header_panel_shown() => {
                self.close_header_panel();
                let controls = self.ring_controls();
                if let Some(index) = controls
                    .iter()
                    .position(|control| control.target == ClickTarget::HeaderActions)
                {
                    self.stand_ring_on(&controls, index);
                }
                true
            }
            _ => false,
        }
    }

    /// The ring left the compact control and the panel: a panel it pinned
    /// goes away with it.
    pub(super) fn header_panel_follow_ring(&mut self) {
        let Some(target) = self
            .key_ring
            .as_ref()
            .and_then(|ring| ring.control.as_ref())
            .map(|control| control.target)
        else {
            return;
        };
        if self.header_reveal.pinned
            && target != ClickTarget::HeaderActions
            && !self.is_folding_header_control(target)
        {
            self.header_reveal.pinned = false;
            self.invalidate_presentation();
        }
    }

    /// The header targets a list of upper-panel or page-surface controls
    /// names, as a narrow header offers them: its compact control first, and
    /// the controls in its panel only while the panel is open.
    pub(super) fn fold_header_targets(&self, targets: &mut Vec<ClickTarget>) {
        if self.header_toggle_area_now().is_none() {
            return;
        }
        if !self.header_panel_shown() {
            targets.retain(|target| !self.is_folding_header_control(*target));
        }
        targets.insert(0, ClickTarget::HeaderActions);
    }
}
