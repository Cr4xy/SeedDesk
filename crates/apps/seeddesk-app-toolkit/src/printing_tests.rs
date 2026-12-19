//! Native print-flow integration; the case assertions remain with print internals.
use crate::printing::test_support::{EditingHost, WindowDriver};
use crate::printing::*;
use crate::shell::test::TestWindow;
use crate::shell::{Key, PointerEvent};
use crate::{geom::Rect, keys, theme};
struct PrintWindow {
    flow: Flow,
    document: EditingHost,
}
impl crate::shell::Application for PrintWindow {
    type Fields<'a> = Fields<'a, &'a mut EditingHost>;
    fn fields(&mut self, _: crate::shell::WindowId) -> Self::Fields<'_> {
        if self.flow.active() {
            Fields::Print(&mut self.flow)
        } else {
            Fields::App(&mut self.document)
        }
    }
    fn paint(&mut self, _: crate::shell::WindowId, frame: &mut crate::shell::Frame<'_>) {
        frame.canvas().clear(theme::role_chrome());
        self.flow.paint(&mut frame.canvas());
    }
    fn key_before_fields(
        &mut self,
        desk: &mut crate::shell::Desk<Self>,
        window: crate::shell::WindowId,
        key: &Key<'_>,
    ) -> bool {
        if self.flow.active() {
            let taken = self.flow.key(key);
            desk.redraw(window);
            return taken;
        }
        false
    }
    fn key(
        &mut self,
        _: &mut crate::shell::Desk<Self>,
        _: crate::shell::WindowId,
        _: &Key<'_>,
    ) -> bool {
        self.flow.active()
    }
    fn pointer_before_fields(
        &mut self,
        desk: &mut crate::shell::Desk<Self>,
        window: crate::shell::WindowId,
        event: &PointerEvent,
    ) -> bool {
        if self.flow.active() {
            let taken = self.flow.pointer(event);
            desk.redraw(window);
            return taken;
        }
        false
    }
    fn pointer(
        &mut self,
        _: &mut crate::shell::Desk<Self>,
        _: crate::shell::WindowId,
        _: &PointerEvent,
    ) -> bool {
        self.flow.active()
    }
}

struct Driver(TestWindow<PrintWindow>);
impl WindowDriver for Driver {
    fn open(id: &'static str, width: i32, height: i32, flow: Flow, document: EditingHost) -> Self {
        Self(TestWindow::open(
            seeddesk_app_ui::stall::SeedDeskComponent::Application(
                seeddesk_app_ui::stall::ApplicationId::declared(id),
            ),
            crate::shell::Window::new("Print", width, height),
            |_, _| PrintWindow { flow, document },
        ))
    }
    fn flow(&self) -> &Flow {
        &self.0.app().flow
    }
    fn flow_mut(&mut self) -> &mut Flow {
        &mut self.0.app_mut().flow
    }
    fn document(&self) -> &EditingHost {
        &self.0.app().document
    }
    fn pixels(&self) -> Vec<u8> {
        self.0.frame().pixels
    }
    fn copied_text(&self) -> Option<String> {
        self.0.copied_text()
    }
    fn click_in(&mut self, area: Rect) -> &mut Self {
        self.0.click_in(area);
        self
    }
    fn type_text(&mut self, text: &str) -> &mut Self {
        self.0.type_text(text);
        self
    }
    fn chord(
        &mut self,
        modifiers: crate::shell::Modifiers,
        key: crate::shell::Keysym,
    ) -> &mut Self {
        self.0.chord(modifiers, key);
        self
    }
    fn press_key(&mut self, key: keys::Key) -> &mut Self {
        self.0.press_key(key);
        self
    }
    fn put_text_on_clipboard(&mut self, text: &str) -> &mut Self {
        self.0.put_text_on_clipboard(text);
        self
    }
    fn settle_transfers(&mut self) -> &mut Self {
        self.0.settle_transfers();
        self
    }
    fn repaint(&mut self) -> &mut Self {
        self.0.repaint();
        self
    }
    fn regional_changed(&mut self, direction: bool) -> &mut Self {
        self.0.regional_changed(direction);
        self
    }
    fn move_to(&mut self, x: f64, y: f64) -> &mut Self {
        self.0.move_to(x, y);
        self
    }
    fn press(&mut self, button: u32) -> &mut Self {
        self.0.press(button);
        self
    }
    fn release(&mut self, button: u32) -> &mut Self {
        self.0.release(button);
        self
    }
}
#[test]
fn pages_layout_controls_use_real_fields_and_invalid_ranges_block_submission() {
    crate::printing::test_support::pages_layout_controls_use_real_fields_and_invalid_ranges_block_submission::<Driver>();
}
#[test]
fn print_numbers_use_the_shell_fields_and_leave_the_document_alone() {
    crate::printing::test_support::print_numbers_use_the_shell_fields_and_leave_the_document_alone::<
        Driver,
    >();
}
#[test]
fn a_press_started_on_disabled_print_stays_unarmed_when_preview_becomes_ready() {
    crate::printing::test_support::a_press_started_on_disabled_print_stays_unarmed_when_preview_becomes_ready::<Driver>();
}
#[test]
fn german_print_window_reflows_controls_live_and_preserves_the_document_snapshot() {
    crate::printing::test_support::german_print_window_reflows_controls_live_and_preserves_the_document_snapshot::<Driver>();
}
