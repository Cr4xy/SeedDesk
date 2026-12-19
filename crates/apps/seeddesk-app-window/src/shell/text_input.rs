//! Field hosts register through their existing Input poll, including hosts
//! which route their own fields. A custom editor supplies the same Context.
use super::*;
use seeddesk_app_ui::text_input::{self, InputData, ManagerData};

impl<A: Application> Shell<A> {
    fn requested_text_input(&mut self) -> Option<(WindowId, seeddesk_ui::composition::Context)> {
        self.desk.focus.and_then(|window| {
            let context = self
                .desk
                .input
                .composition_context()
                .cloned()
                .or_else(|| self.app.text_input_context(window));
            context
                .filter(|c| c.validate().is_ok())
                .map(|c| (window, c))
        })
    }
    pub(super) fn sync_text_input(&mut self) {
        let mut requested = self.requested_text_input();
        if self
            .desk
            .text_context
            .as_ref()
            .map(|(w, c)| (*w, c.target.identity))
            != requested.as_ref().map(|(w, c)| (*w, c.target.identity))
        {
            if let Some(old) = self.desk.text_context.as_ref().map(|(w, _)| *w) {
                self.app.text_input_reset(&mut self.desk, old);
                // Re-query text input after reset because reset can invalidate a custom editor's
                // live target.
                requested = self.requested_text_input();
            }
        }
        if let Some((window, context)) = &requested {
            if let Some(surface) = self.desk.surface(*window).cloned() {
                self.desk
                    .text_input
                    .set_context(&surface, Some(context.clone()));
            }
        } else {
            self.desk.text_input.clear();
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(peer) = &mut self.desk.text_input_peer {
            let acknowledge = peer.take_acknowledgement();
            peer.set_context(requested.as_ref().map(|(_, c)| c.clone()), acknowledge);
        }
        self.desk.text_context = requested;
    }
    pub(super) fn cancel_text_input(&mut self, window: WindowId) {
        if self
            .desk
            .text_context
            .as_ref()
            .is_some_and(|(w, _)| *w == window)
        {
            self.desk.text_input.clear();
            self.desk.input.reset_composition();
            self.desk.text_context = None;
            self.app.text_input_reset(&mut self.desk, window);
            #[cfg(any(test, feature = "test-support"))]
            if let Some(peer) = &mut self.desk.text_input_peer {
                peer.set_context(None, false);
            }
            self.desk.redraw(window);
        }
    }
    pub(super) fn composition_arrived(&mut self, window: WindowId, transaction: TextTransaction) {
        if self.fence_admits(window, || {
            super::fence::Held::Composition(transaction.clone())
        }) {
            return;
        }
        if self.desk.focus != Some(window)
            || !self
                .desk
                .text_context
                .as_ref()
                .is_some_and(|(w, c)| *w == window && c.target == transaction.target)
        {
            return;
        }
        self.desk.repeat.cancel();
        if self.desk.input.receive_composition(transaction.clone()) {
            // Settle/poll immediately so subsequent events in this dispatch see committed bytes
            // before cancelling composition.
            self.settle_fields();
            if self.desk.input.has_pending_composition() && A::ROUTES_ITS_OWN_FIELDS {
                let now = self.desk.now();
                self.app.poll(&mut self.desk, now);
            }
            self.desk.redraw(window);
        } else if self
            .app
            .text_input_transaction(&mut self.desk, window, &transaction)
        {
            self.desk.redraw(window);
        }
        self.sync_text_input();
    }
}
impl<A: Application> text_input::Handler for Shell<A> {
    fn text_input(&mut self) -> &mut TextInput {
        &mut self.desk.text_input
    }
    fn text_input_enter(&mut self, _surface: &WlSurface) {
        self.sync_text_input();
    }
    fn text_input_leave(&mut self, surface: &WlSurface) {
        if let Some(window) = self.desk.window_of(surface) {
            self.cancel_text_input(window);
        }
    }
    fn text_input_transaction(&mut self, surface: &WlSurface, transaction: TextTransaction) {
        if let Some(window) = self.desk.window_of(surface) {
            self.composition_arrived(window, transaction);
        }
    }
}
smithay_client_toolkit::reexports::client::delegate_dispatch!(@<A:Application> Shell<A>: [text_input::Manager:ManagerData]=>TextInput);
smithay_client_toolkit::reexports::client::delegate_dispatch!(@<A:Application> Shell<A>: [text_input::Input:InputData]=>TextInput);
