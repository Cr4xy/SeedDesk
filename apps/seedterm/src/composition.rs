//! Terminal composition owns no command-line model: screen output is never
//! advertised as editable surrounding text. Commit bytes go straight to Tab's
//! normal input queue exactly once; preedit is a local shared-text overlay.
use super::App;
use seeddesk_ui::composition::{
    self, Context, CursorRectangle, Preedit, Purpose, Target, Transaction,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Subject {
    tab: u64,
}
#[derive(Default)]
pub(super) struct State {
    subject: Option<Subject>,
    epoch: u64,
    context: Option<Context>,
    preedit: Option<Preedit>,
}
impl App {
    fn composition_subject(&self) -> Option<Subject> {
        if !self.focused || self.confirm.is_some() || self.search.bar.has_keys() || self.exit {
            return None;
        }
        let tab = self.tab()?;
        Some(Subject { tab: tab.id })
    }
    pub fn cancel_composition(&mut self) {
        self.redraw |= self.composition.preedit.take().is_some();
        self.composition.epoch = self.composition.epoch.wrapping_add(1);
        self.composition.subject = None;
        self.composition.context = None;
    }
    pub fn terminal_preedit(&self) -> Option<&Preedit> {
        (self.composition.subject == self.composition_subject())
            .then_some(self.composition.preedit.as_ref())
            .flatten()
    }
    pub fn composition_context(&mut self) -> Option<Context> {
        let Some(subject) = self.composition_subject() else {
            self.cancel_composition();
            return None;
        };
        if self.composition.subject != Some(subject) {
            self.cancel_composition();
            self.composition.subject = Some(subject);
        }
        let layout = crate::layout::compute(self);
        let tab = self.tab()?;
        let mut cursor = tab.screen.cursor_position();
        cursor.row = cursor.row.saturating_sub(tab.screen.first_visible_row());
        let scale = self.scale.max(1);
        self.composition_text.set_scale(scale);
        let offset = self
            .terminal_preedit()
            .filter(|p| p.cursor_begin >= 0)
            .map_or(0, |preedit| {
                self.composition_text
                    .layout_line(&preedit.text, self.text_size as f32)
                    .caret_x(seeddesk_ui::text_layout::Caret {
                        byte: preedit.cursor_begin as usize,
                        affinity: seeddesk_ui::text_layout::Affinity::Leading,
                    })
                    .unwrap_or(0.0)
                    .round() as i32
            });
        let context = Context {
            target: Target {
                identity: tab.id,
                revision: self.composition.epoch,
            },
            purpose: Purpose::Terminal,
            sensitive: false,
            cursor_rectangle: CursorRectangle {
                x: (layout.grid.x + cursor.column as i32 * self.metrics.advance) / scale + offset,
                y: (layout.grid.y + cursor.row as i32 * self.metrics.height) / scale,
                width: (self.metrics.advance / scale).max(1),
                height: (self.metrics.height / scale).max(1),
            },
            surrounding: None,
        };
        self.composition.context = Some(context.clone());
        Some(context)
    }
    pub fn composition_transaction(&mut self, transaction: &Transaction) -> bool {
        if self.composition.subject != self.composition_subject() {
            self.cancel_composition();
            return false;
        }
        let Some(context) = self.composition.context.as_ref() else {
            return false;
        };
        let Ok(plan) = composition::apply("", 0, 0, context, transaction) else {
            return false;
        };
        if let Some(text) = &transaction.update.commit {
            let Some(tab) = self.tabs.get_mut(self.active) else {
                return false;
            };
            tab.screen.scroll_to_bottom();
            tab.send(text.as_bytes());
            // Consume this target even for an empty commit. A duplicate done
            // must never append another copy to the PTY input queue.
            self.cancel_composition();
            self.composition.subject = self.composition_subject();
        }
        self.composition.preedit = plan.preedit;
        self.redraw = true;
        true
    }
}
