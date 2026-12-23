//! Naming a new archive or the folder one is extracted into: the suggested name is one nothing
//! there has yet, and a format is one press instead of an ending to type.
use super::*;
use crate::explorer_locale as ui;

/// A suggestion being held against what is on disk. Typing over it meanwhile keeps what was typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Suggested {
    request: u64,
    dialog: u64,
    revision: u64,
}

impl App {
    pub const ARCHIVE_FORMAT_ACTION: WidgetSource = widget_source!(Action);

    pub(super) fn prepare_archive_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            self.say_quiet_key("Choose something to compress.");
            return;
        }
        let suggestion = archive::creation_name(&paths);
        let count = paths.len();
        self.dialog = Some(
            Dialog::new(
                DialogKind::CreateArchive { paths },
                ui::counted("archive.title.count", count, &[]),
                ui::Presented::with_detail(
                    ui::key("archive.create.destination"),
                    self.directory.display().to_string(),
                ),
            )
            .with_selected_field(Field::new(suggestion))
            .confirming(ui::key("Compress")),
        );
        self.suggest_free_name();
    }

    pub(super) fn begin_extract(&mut self, entry: Entry) {
        if self.remote.projected(&entry.path) || self.working() {
            return;
        }
        if entry.is_directory() || !archive::is_archive(&entry.path) {
            self.say_quiet_key("Choose one archive to extract.");
            return;
        }
        if entry.link {
            self.say_quiet(archive::chosen_link_refusal(&entry.name));
            return;
        }
        let suggestion = archive::extraction_name(&entry.path);
        let destination_dir = entry
            .path
            .parent()
            .unwrap_or(&self.directory)
            .display()
            .to_string();
        let title = ui::owned("Extract {name}", &[("name", &entry.name)]);
        self.dialog = Some(
            Dialog::new(
                DialogKind::ExtractArchive {
                    archive: entry.path,
                },
                title,
                ui::Presented::with_detail(ui::key("archive.extract.destination"), destination_dir),
            )
            .with_selected_field(Field::new(suggestion))
            .confirming(ui::key("Extract")),
        );
        self.suggest_free_name();
    }

    /// Ask a worker for the first free form of the name the dialog suggests.
    fn suggest_free_name(&mut self) {
        let Some(dialog) = &self.dialog else { return };
        let Some(field) = &dialog.field else { return };
        let (folder, numbered_before) = match &dialog.kind {
            DialogKind::CreateArchive { .. } => (
                self.directory.as_path(),
                archive::creation_stem(field.text()),
            ),
            DialogKind::ExtractArchive { archive } => (
                archive.parent().unwrap_or(&self.directory),
                field.text().len(),
            ),
            _ => return,
        };
        let request = allocate_listing_request();
        let check = Request::FindFreeName {
            request,
            folder: folder.to_path_buf(),
            name: field.text().to_owned(),
            numbered_before,
        };
        self.suggested_name = Some(Suggested {
            request,
            dialog: dialog.identity,
            revision: field.content_revision(),
        });
        self.ask_check(check);
    }

    /// The free name a worker found, put in place of the suggestion nobody has touched.
    pub(crate) fn free_name_found(&mut self, request: u64, name: Option<String>) -> bool {
        let Some(suggested) = self
            .suggested_name
            .take_if(|suggested| suggested.request == request)
        else {
            return false;
        };
        let Some(field) = self
            .dialog
            .as_mut()
            .filter(|dialog| dialog.identity == suggested.dialog && !dialog.busy())
            .and_then(|dialog| dialog.field.as_mut())
            .filter(|field| field.content_revision() == suggested.revision)
        else {
            return false;
        };
        match name {
            Some(name) if name != field.text() => {
                let selected = !field.selected().is_empty();
                *field = Field::new(name);
                if selected {
                    field.select_all();
                }
                true
            }
            _ => false,
        }
    }

    /// Which of [`archive::CREATION_PRESETS`] the typed name ends in, in the open dialog that
    /// makes an archive.
    pub fn archive_format(&self) -> Option<usize> {
        let dialog = self
            .dialog
            .as_ref()
            .filter(|dialog| dialog.makes_archive())?;
        let name = dialog.field.as_ref()?.text();
        let ending = &name[archive::creation_stem(name)..];
        archive::CREATION_PRESETS
            .iter()
            .position(|preset| ending.eq_ignore_ascii_case(preset))
    }

    /// Give the typed name the ending of one offered format. The rest of it stays, and is
    /// numbered only where something already has the new name.
    pub(super) fn choose_archive_format(&mut self, index: usize) {
        let Some(preset) = archive::CREATION_PRESETS.get(index) else {
            return;
        };
        if self.archive_format() == Some(index) {
            return;
        }
        let Some(dialog) = self
            .dialog
            .as_mut()
            .filter(|dialog| dialog.makes_archive() && !dialog.busy())
        else {
            return;
        };
        let Some(field) = &mut dialog.field else {
            return;
        };
        let name = archive::with_creation_preset(field.text(), preset);
        *field = Field::new(name);
        dialog.set_complaint(None);
        self.window_paste = None;
        self.suggest_free_name();
    }

    /// Left and Right between the formats while the keys stand on them.
    pub(super) fn archive_format_key(&mut self, key: Key) -> bool {
        let count = archive::CREATION_PRESETS.len();
        let Some(next) = crate::choice::key(key, None, self.archive_format(), count) else {
            return false;
        };
        self.choose_archive_format(next);
        true
    }
}

#[cfg(test)]
#[path = "archive_flow_tests.rs"]
mod tests;
