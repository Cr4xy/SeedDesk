//! A single name shares the browser's field, paste and worker lifetime with
//! other name requests. Its only surface is the existing label in the list.
use super::*;

fn stem_end(name: &str, directory: bool) -> usize {
    if !directory {
        let path = Path::new(name);
        if archive::is_archive(path) {
            let stem = archive::extraction_name(path);
            if name.starts_with(&stem) {
                return stem.len();
            }
        }
        if let Some(dot) = name
            .rfind('.')
            .filter(|&dot| dot > 0 && dot + 1 < name.len())
        {
            return dot;
        }
    }
    name.len()
}

fn select_part(field: &mut Field, directory: bool, cycle: bool) {
    let end = field.text().len();
    let stem = stem_end(field.text(), directory);
    let range = match field.selection() {
        (0, to) if cycle && to == stem && stem < end => (stem + 1, end),
        (from, to) if cycle && from == stem + 1 && to == end => (0, end),
        _ => (0, stem),
    };
    field.place_caret(range.0, false);
    field.place_caret(range.1, true);
}

impl App {
    pub(crate) fn rename_path(&self) -> Option<&Path> {
        match &self.dialog.as_ref()?.kind {
            DialogKind::Rename { path } => Some(path),
            _ => None,
        }
    }

    pub fn renaming(&self) -> bool {
        self.rename_path().is_some()
    }

    pub(super) fn edit_name(&mut self, entry: &Entry) {
        // Scrolling may have left the selection off screen: the view comes
        // back to it, so typing is never captured for an invisible field.
        self.scroll_to_selection();
        if layout::visible_name(self, &entry.path).is_none() {
            // The rows around it may still have to be read.
            self.service_listing_model();
            if self.listing_viewport_pending()
                && self.defer_listing_action(listing_ui::DeferredAction::Rename)
            {
                return;
            }
            self.say_trouble_key("listing.selection.unavailable");
            return;
        }
        let mut field = Field::new(entry.name.clone());
        select_part(&mut field, entry.is_directory(), false);
        self.last_click = None;
        self.cancel_press();
        self.clear_press_tracking();
        self.stable_rows.pointer(true);
        self.dialog = Some(
            Dialog::new(
                DialogKind::Rename {
                    path: entry.path.clone(),
                },
                ui::key("Rename"),
                String::new(),
            )
            .with_field(field)
            .confirming(ui::key("Rename")),
        );
    }

    pub(super) fn rename_key(&mut self, key: Key, modifiers: TextFieldModifiers) -> bool {
        if !self.renaming() {
            return false;
        }
        if matches!(key, Key::PageUp | Key::PageDown) {
            return true;
        }
        if !matches!(key, Key::Tab | Key::F2) {
            return false;
        }
        if modifiers.control
            || modifiers.logo
            || modifiers.alt
            || self.dialog.as_ref().is_some_and(Dialog::busy)
        {
            return true;
        }
        if key == Key::F2 {
            let directory = self.single_selection().is_some_and(Entry::is_directory);
            if let Some(field) = self.dialog.as_mut().and_then(|d| d.field.as_mut()) {
                select_part(field, directory, true);
            }
        } else {
            let next = self
                .rename_path()
                .and_then(|path| self.row_index(path))
                .and_then(|index| index.checked_add_signed(if modifiers.shift { -1 } else { 1 }))
                .filter(|&index| index < self.row_count());
            self.dialog.as_mut().unwrap().rename_next = next;
            self.confirm_dialog();
        }
        true
    }

    pub(super) fn rename_edited(&mut self) {
        if self.renaming() {
            let edit = self.dialog.as_mut().unwrap();
            if edit.complaint.is_some() {
                edit.rename_failed = false;
                edit.set_complaint(None);
            }
        }
    }

    /// Select in the original order. A subsequent read applies that selection
    /// to the old model before carrying its paths across the re-sort.
    pub(super) fn finish_rename(&mut self, next: Option<usize>, outcome: Option<Outcome>) {
        self.dialog = None;
        self.window_paste = None;
        if let Some(index) = next {
            self.select(index);
        }
        if let Some(outcome) = outcome {
            self.apply_finished(outcome);
        }
        self.settle_file_rows();
        if next.is_some() {
            self.begin_rename();
        }
    }

    pub(super) fn slow_name_click(
        &self,
        target: Target,
        time: u32,
        modifiers: TextFieldModifiers,
    ) -> bool {
        let Target::Row(index) = target else {
            return false;
        };
        let Some((last, _, _, previous)) = self.last_click else {
            return false;
        };
        if modifiers != TextFieldModifiers::default()
            || previous != target
            || time.wrapping_sub(last) <= DOUBLE_CLICK_MILLISECONDS
            || self.selection_count() != 1
            || !self.is_selected(index)
            || self.in_trash()
            || self.projected_root()
            || self.busy.is_some()
        {
            return false;
        }
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let list = layout::compute(self).list;
        list.label(list.table.row(index))
            .intersect(list.body)
            .holds(f64::from(x), f64::from(y))
    }
}
