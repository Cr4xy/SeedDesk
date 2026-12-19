//! Non-GUI boundary: these actions own the provider and actual native Copy.
use super::super::app::App;
use super::{CopyFailure, Scalar};
use seeddesk_app_ui::clipboard::Clipboard;

impl App {
    pub fn open_characters(&mut self) {
        self.characters.open();
    }
    pub fn query_characters(&mut self, query: String) {
        self.characters.search(query);
    }
    pub fn select_character(&mut self, scalar: Scalar) -> bool {
        self.characters.select(scalar)
    }
    pub fn copy_character(
        &mut self,
        clipboard: &mut Clipboard,
        scalar: Scalar,
    ) -> Result<(), CopyFailure> {
        self.characters.copy_to(clipboard, scalar)
    }
    pub fn close_characters(&mut self) {
        self.characters.close();
    }
}
