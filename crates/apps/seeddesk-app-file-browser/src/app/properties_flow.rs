//! The one Properties dialog: what the chosen entries are, read on a worker that waits for no
//! file operation, and the access boxes of a single one ([`super::permissions_dialog`]).
use super::*;
use crate::deletion::Paths;
use crate::explorer_locale as ui;
use crate::file_properties::{
    Found, Inspect, Interest, Kind, Metadata, Properties, Several, Subject, Total,
};
use crate::localtime;
use crate::regional;

/// What the open dialog is about. Dropping it ends its inspection.
#[derive(Debug)]
pub struct PropertiesView {
    inspection: u64,
    paths: Paths,
    /// The other program's request this dialog answers, if one did ask.
    asked_by: Option<u64>,
    /// Whether the single entry was listed as a link, until it was read.
    listed_as_link: bool,
    subject: Option<Subject>,
    total: Option<Total>,
    _interest: Interest,
}

impl PropertiesView {
    fn single(&self) -> Option<&Path> {
        match self.paths.as_slice() {
            [path] => Some(path),
            _ => None,
        }
    }

    fn read(&self) -> Option<&Properties> {
        match &self.subject {
            Some(Subject::One(read)) => Some(read),
            _ => None,
        }
    }

    fn is_link(&self) -> bool {
        self.read()
            .map_or(self.listed_as_link, |read| match &read.metadata {
                Ok(metadata) => metadata.kind == Kind::Symlink,
                Err(_) => self.listed_as_link,
            })
    }

    /// Where the link leads, when something is there.
    fn target(&self) -> Option<&Path> {
        let link = self.read()?.link.as_ref()?;
        link.metadata.is_ok().then_some(link.place.as_deref()?)
    }
}

fn fact(label: &'static str, value: &str) -> String {
    ui::format_or_detail(
        "permissions.fact",
        &[("label", ui::text(label)), ("value", value)],
        label,
        value.to_owned(),
    )
}

fn shown_path(path: &Path) -> String {
    crate::hidden_characters::on_one_line(&path.to_string_lossy()).into_owned()
}

const fn kind(kind: Kind) -> &'static str {
    match kind {
        Kind::File => "properties.kind.file",
        Kind::Directory => "properties.kind.folder",
        Kind::Symlink => "properties.kind.link",
        Kind::Socket => "properties.kind.socket",
        Kind::Fifo => "properties.kind.pipe",
        Kind::BlockDevice => "properties.kind.block",
        Kind::CharacterDevice => "properties.kind.character",
        Kind::Other => "properties.kind.other",
    }
}

fn exact_size(bytes: u64) -> String {
    ui::format(
        "properties.size.exact",
        &[
            ("size", &files::format_size(bytes)),
            ("bytes", &regional::integer(bytes)),
        ],
    )
}

/// How much is in something that had to be counted, saying whether that is all of it.
fn counted_size(total: Option<Total>) -> String {
    let Some(total) = total else {
        return ui::text("properties.size.waiting").to_owned();
    };
    let items = ui::items(usize::try_from(total.items).unwrap_or(usize::MAX));
    let key = match (total.done, total.complete, total.remembered) {
        (true, true, _) => {
            return ui::format(
                "properties.size.counted",
                &[("size", &exact_size(total.bytes)), ("items", &items)],
            )
        }
        (true, false, _) => "properties.size.floor",
        (false, _, true) => "properties.size.estimate",
        (false, _, false) => "properties.size.counting",
    };
    ui::format(
        key,
        &[
            ("size", &files::format_size(total.bytes)),
            ("items", &items),
        ],
    )
}

/// A name with its number behind it, or the number alone.
fn account(name: Option<&str>, id: u32) -> String {
    let id = id.to_string();
    match name {
        Some(name) => ui::format_or_detail(
            "properties.account",
            &[("name", name), ("id", &id)],
            "properties.label.owner",
            id.clone(),
        ),
        None => id,
    }
}

/// The dialog's own words: one fact a line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PropertiesPresentation {
    pub message: String,
    pub note: Option<String>,
}

impl App {
    pub const PROPERTIES_ACTION: WidgetSource = widget_source!(Action);

    pub fn properties_available(&self) -> bool {
        let some = match self.context_menu.map(|menu| menu.about) {
            Some(MenuAbout::Entry(index)) => self.row(index).is_some(),
            _ => {
                self.selection_count() > 0
                    || (self.uses_listing_model() && self.listing_selection_pending())
            }
        };
        some && self.worker_available
            && self.dialog.is_none()
            && !self.in_trash()
            && !self.projected_root()
    }

    /// Show the chosen items' properties, where that can be done now.
    pub(crate) fn open_properties(&mut self) {
        self.run_command(ContextMenuAction::Properties as u32, false);
    }

    pub(super) fn begin_properties(&mut self) {
        if self.defer_listing_action(super::listing_ui::DeferredAction::Properties) {
            return;
        }
        if !self.properties_available() {
            self.say_quiet_key(if self.worker_available {
                "properties.choose"
            } else {
                "This window can no longer reach its workers. Close and reopen File Explorer."
            });
            return;
        }
        if self.selection_count() > 1
            && self.gather_listing_paths(
                crate::listing_worker::SelectionPurpose::Properties,
                crate::listing_model::PathFilter::Everything,
            )
        {
            return;
        }
        let paths = self.selected_paths();
        self.show_properties(paths.into(), None);
    }

    /// Open the dialog about `paths`, answering another program's request when `asked_by` names
    /// one.
    pub(super) fn show_properties(&mut self, paths: Paths, asked_by: Option<u64>) -> bool {
        if self.dialog.is_some() || !self.worker_available || paths.as_slice().is_empty() {
            return false;
        }
        let title = match paths.as_slice() {
            [path] => {
                let name = files::display_name(path);
                ui::owned(
                    "properties.title.name",
                    &[("name", &crate::hidden_characters::on_one_line(&name))],
                )
            }
            paths => ui::counted("properties.title.count", paths.len(), &[]),
        };
        let listed_as_link = match paths.as_slice() {
            [path] => self
                .single_selection()
                .is_some_and(|entry| entry.path == *path && entry.link),
            _ => false,
        };
        self.cancel_press();
        self.context_menu = None;
        let mut dialog =
            Dialog::new(DialogKind::Properties, title, String::new()).cancelling(ui::key("Close"));
        dialog.permission_focus = permissions_dialog::FIRST_PERMISSION;
        self.dialog = Some(dialog);
        self.name_controls = None;
        self.inspect_properties(paths, asked_by, listed_as_link, true);
        if self.properties_show_access() {
            if let Some(path) = self.properties_path() {
                self.inspect_file_permissions(path);
            }
        }
        self.settle_properties_answers();
        true
    }

    fn inspect_properties(
        &mut self,
        paths: Paths,
        asked_by: Option<u64>,
        listed_as_link: bool,
        count: bool,
    ) {
        let inspection = next_foreground_identity();
        let (interest, request) = Inspect::new(inspection, paths.clone(), count);
        // What is on screen stays there while the same entries are read again.
        let (subject, total) = self
            .properties
            .take()
            .filter(|view| view.paths == paths)
            .map_or((None, None), |view| (view.subject, view.total));
        self.properties = Some(PropertiesView {
            inspection,
            paths,
            asked_by,
            listed_as_link,
            subject,
            total,
            _interest: interest,
        });
        self.ask(Request::InspectProperties(request));
    }

    /// Read everything again, on request or, without counting folders, after access changed.
    pub(super) fn reread_properties(&mut self, count: bool) {
        let Some(view) = &self.properties else {
            return;
        };
        let (paths, asked_by, link) = (view.paths.clone(), view.asked_by, view.is_link());
        self.inspect_properties(paths, asked_by, link, count);
    }

    pub(super) fn properties_found(&mut self, found: Found) -> bool {
        let Some(view) = &mut self.properties else {
            return false;
        };
        match found {
            Found::Read {
                inspection,
                subject,
            } if inspection == view.inspection => view.subject = Some(subject),
            Found::Counted { inspection, total } if inspection == view.inspection => {
                if view.total == Some(total) {
                    return false;
                }
                view.total = Some(total);
            }
            _ => return false,
        }
        self.settle_properties_answers();
        true
    }

    /// The answers follow what the entry turned out to be: a link has no access of its own to
    /// change, and leads somewhere instead.
    fn settle_properties_answers(&mut self) {
        let Some(view) = &self.properties else {
            return;
        };
        let (confirm, alternative) = if view.is_link() {
            (None, "properties.open_target")
        } else {
            (view.single().is_some().then_some("Apply"), "Refresh")
        };
        if let Some(dialog) = self
            .dialog
            .as_mut()
            .filter(|dialog| dialog.kind == DialogKind::Properties)
        {
            match confirm {
                Some(key) => dialog.set_label(2, ui::key(key).into()),
                None => dialog.clear_label(2),
            }
            dialog.set_label(3, ui::key(alternative).into());
        }
    }

    pub(super) fn properties_dialog_open(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| dialog.kind == DialogKind::Properties)
    }

    fn properties_path(&self) -> Option<PathBuf> {
        self.properties
            .as_ref()
            .and_then(PropertiesView::single)
            .map(Path::to_path_buf)
    }

    /// Whether the dialog shows access boxes: for one entry that is no link.
    pub(crate) fn properties_show_access(&self) -> bool {
        self.properties
            .as_ref()
            .is_some_and(|view| view.single().is_some() && !view.is_link())
    }

    /// Whether the dialog is about a link, whose other answer goes where it leads.
    pub(crate) fn properties_lead_on(&self) -> bool {
        self.properties
            .as_ref()
            .is_some_and(PropertiesView::is_link)
    }

    pub(super) fn properties_alternative_ready(&self) -> bool {
        let Some(view) = &self.properties else {
            return false;
        };
        if view.is_link() {
            return view.target().is_some();
        }
        self.worker_available && !self.permissions_applying()
    }

    pub(super) fn take_properties_alternative(&mut self) {
        let Some(index) = self.dialog.as_ref().and_then(Dialog::alternative_index) else {
            return;
        };
        if !self.permission_control_enabled(Target::DialogButton(index)) {
            return;
        }
        if self.properties_lead_on() {
            self.open_link_target();
        } else {
            self.refresh_properties();
        }
    }

    pub(super) fn refresh_properties(&mut self) {
        if self.permissions_applying() {
            return;
        }
        self.reread_properties(true);
        if self.properties_show_access() {
            if let Some(path) = self.properties_path() {
                self.inspect_file_permissions(path);
            }
        }
    }

    /// Go to the folder the link's target stands in and choose the target there.
    fn open_link_target(&mut self) {
        let Some(place) = self
            .properties
            .as_ref()
            .and_then(PropertiesView::target)
            .map(Path::to_path_buf)
        else {
            return;
        };
        self.cancel_dialog();
        match place.parent() {
            Some(parent) => {
                let parent = parent.to_path_buf();
                self.go(&parent);
                self.choose_when_listed(&place);
            }
            None => self.go(&place),
        }
    }

    /// Close, from its button, from Escape or because the asking program went away. While a
    /// change of access is being applied the dialog stays, so its result has somewhere to be
    /// shown.
    pub(super) fn close_properties_dialog(&mut self) {
        if self.close_file_permissions() {
            self.properties = None;
            self.dialog = None;
            self.name_controls = None;
        }
    }

    /// Show what another program asked about. `lifetime` names its request until the dialog is
    /// closed.
    pub fn show_properties_for_file_manager(&mut self, lifetime: u64, paths: Vec<PathBuf>) -> bool {
        !self.file_manager_deferred() && self.show_properties(paths.into(), Some(lifetime))
    }

    /// The other program's request the open dialog answers.
    pub fn file_manager_properties(&self) -> Option<u64> {
        self.properties.as_ref()?.asked_by
    }

    /// The asking program withdrew its request, so a dialog still about it goes.
    pub fn withdraw_file_manager_properties(&mut self, lifetime: u64) {
        if self.file_manager_properties() == Some(lifetime) {
            self.cancel_dialog();
            if let Some(view) = &mut self.properties {
                view.asked_by = None;
            }
        }
    }

    pub(super) fn properties_key(&mut self, key: Key, modifiers: TextFieldModifiers) -> bool {
        let plain = !(modifiers.control || modifiers.alt || modifiers.logo);
        if plain && key == Key::F5 {
            self.refresh_properties();
            return true;
        }
        self.properties_show_access() && self.permission_key(key, modifiers)
    }

    pub fn properties_presentation(&self) -> PropertiesPresentation {
        let Some(view) = &self.properties else {
            return PropertiesPresentation::default();
        };
        let mut lines = Vec::new();
        match &view.subject {
            None => lines.extend(view.paths.as_slice().iter().take(4).map(|p| shown_path(p))),
            Some(Subject::One(read)) => self.entry_facts(view, read, &mut lines),
            Some(Subject::Several(several)) => several_facts(several, view.total, &mut lines),
        }
        // Room for everything that is still to come, so that nothing moves when it does.
        let least = match (view.single(), view.is_link()) {
            (Some(_), true) => 16,
            (Some(_), false) => 13,
            (None, _) => 6,
        };
        lines.resize(lines.len().max(least), String::new());
        let waiting = view.subject.is_none();
        PropertiesPresentation {
            message: lines.join("\n"),
            note: waiting.then(|| ui::text("properties.reading").to_owned()),
        }
    }

    fn entry_facts(&self, view: &PropertiesView, read: &Properties, lines: &mut Vec<String>) {
        lines.push(fact(
            "Name",
            &crate::hidden_characters::on_one_line(&read.name.to_string_lossy()),
        ));
        if let Some(parent) = read.path.parent() {
            lines.push(fact("properties.label.folder", &shown_path(parent)));
        }
        let metadata = match &read.metadata {
            Ok(metadata) => metadata,
            Err(reason) => {
                lines.push(ui::detail("properties.unreadable", reason));
                return;
            }
        };
        lines.push(fact("properties.label.kind", ui::text(kind(metadata.kind))));
        if let Some(link) = &read.link {
            match &link.target {
                Ok(target) => lines.push(fact("properties.label.target", &shown_path(target))),
                Err(reason) => lines.push(ui::detail("properties.target.unreadable", reason)),
            }
            lines.push(match &link.metadata {
                Ok(target) if target.kind == Kind::Directory => fact(
                    "properties.label.target_is",
                    ui::text("properties.kind.folder"),
                ),
                Ok(target) => fact(
                    "properties.label.target_is",
                    &ui::format(
                        "properties.target.kind",
                        &[
                            ("kind", ui::text(kind(target.kind))),
                            ("size", &exact_size(target.bytes)),
                        ],
                    ),
                ),
                Err(reason) => ui::detail("properties.target.missing", reason),
            });
        }
        self.metadata_facts(view, read, metadata, lines);
    }

    fn metadata_facts(
        &self,
        view: &PropertiesView,
        read: &Properties,
        metadata: &Metadata,
        lines: &mut Vec<String>,
    ) {
        let when = |seconds: i64| {
            regional::date_time(localtime::civil(seconds, self.zone.offset_at(seconds)))
        };
        let folder = metadata.kind == Kind::Directory;
        lines.push(fact(
            "Size",
            &if folder {
                counted_size(view.total)
            } else {
                exact_size(metadata.bytes)
            },
        ));
        // What a folder's own entry takes says nothing about what is in it.
        if !folder {
            lines.push(fact(
                "properties.label.allocated",
                &files::format_size(metadata.allocated_bytes),
            ));
        }
        lines.push(fact("Modified", &when(metadata.modified.seconds)));
        lines.push(fact(
            "properties.label.accessed",
            &when(metadata.accessed.seconds),
        ));
        // Unix's change time is when the entry's name, owner, access or contents last changed,
        // never when it was made.
        lines.push(fact(
            "properties.label.changed",
            &when(metadata.changed.seconds),
        ));
        lines.push(fact(
            "properties.label.created",
            &metadata.created.map_or_else(
                || ui::text("properties.created.unknown").to_owned(),
                |created| when(localtime::unix_seconds(created)),
            ),
        ));
        lines.push(fact(
            "properties.label.owner",
            &account(read.owner.as_deref(), metadata.uid),
        ));
        lines.push(fact(
            "properties.label.group",
            &account(read.group.as_deref(), metadata.gid),
        ));
        if metadata.kind == Kind::Symlink {
            lines.push(fact(
                "permissions.label.current",
                &permissions_dialog::access(metadata.mode),
            ));
        }
        lines.push(fact(
            "properties.label.links",
            &regional::integer(metadata.hard_links),
        ));
        lines.push(fact(
            "properties.label.identity",
            &ui::format(
                "properties.identity",
                &[
                    ("inode", &metadata.inode.to_string()),
                    ("device", &metadata.device.to_string()),
                ],
            ),
        ));
    }
}

fn several_facts(several: &Several, total: Option<Total>, lines: &mut Vec<String>) {
    if let Some(parent) = &several.parent {
        lines.push(fact("properties.label.folder", &shown_path(parent)));
    }
    for (label, count) in [
        ("properties.label.files", several.files),
        ("properties.label.folders", several.folders),
        ("properties.label.others", several.others),
        ("properties.label.failed", several.unreadable),
    ] {
        if count > 0 {
            lines.push(fact(label, &regional::integer(count)));
        }
    }
    lines.push(fact("Size", &counted_size(total)));
}

#[cfg(test)]
#[path = "properties_flow_tests.rs"]
mod tests;
