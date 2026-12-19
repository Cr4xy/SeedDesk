use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NewAppField {
    /// Location dropdown at the head of the title row (SeedDesk or an asset repository); arrows
    /// cycle places while closed and Space opens the list.
    Location,
    #[default]
    Title,
    Description,
    /// Toggle deciding whether the opening tells the agent to ask open questions or answer them
    /// itself; Space toggles it like the model grid.
    Interactive,
    Models,
}

impl NewAppField {
    /// Tab focus order matching the card layout; focus starts in Title so Shift+Tab reaches
    /// Location before it.
    pub(super) const ALL: [NewAppField; 5] = [
        NewAppField::Location,
        NewAppField::Title,
        NewAppField::Description,
        NewAppField::Interactive,
        NewAppField::Models,
    ];

    pub(crate) fn moved(self, steps: i32) -> Self {
        let here = Self::ALL
            .iter()
            .position(|field| *field == self)
            .unwrap_or(0);
        let count = i32::try_from(Self::ALL.len()).unwrap_or(1);
        let index = (i32::try_from(here).unwrap_or(0) + steps).rem_euclid(count);
        Self::ALL[usize::try_from(index).unwrap_or(0)]
    }

    pub(crate) fn is_text(self) -> bool {
        matches!(self, NewAppField::Title | NewAppField::Description)
    }
}

/// State for the (+) New App form; starts an ordinary chat on the chosen model whose only
/// difference is the standardized opening instruction built here.
#[derive(Debug)]
pub(crate) struct NewAppForm {
    pub(crate) title: Editor,
    pub(crate) description: Editor,
    pub(crate) description_geometry: std::cell::RefCell<crate::DraftGeometryCache>,
    pub(crate) description_revision: std::cell::Cell<u64>,
    pub(crate) description_scale: std::cell::Cell<f32>,
    pub(crate) description_paint_pending: std::cell::Cell<bool>,
    pub(crate) description_paint_failed: std::cell::Cell<bool>,
    pub(super) title_history: EditHistory,
    pub(super) description_history: EditHistory,
    /// Desired pixel column across short lines during vertical movement.
    pub(super) description_column: Option<f32>,
    /// At a soft wrap, the same byte belongs to two rows. Retain the row
    /// explicitly reached by a click or vertical movement.
    pub(crate) description_line_start: Option<usize>,
    /// A late clipboard reply belongs to this form, even after it closes.
    pub(super) paste_identity: String,
    /// First visible wrapped line of description; wheel/scrollbar can scroll away without moving
    /// the caret, while editing snaps back to reveal it.
    pub(crate) description_scroll: usize,
    pub(crate) focus: NewAppField,
    /// Whether the opening instructs the agent to ask questions before building; alters only that
    /// single prompt sentence.
    pub(crate) interactive: bool,
    /// Offered destinations: SeedDesk first, then configured asset repositories in user order;
    /// holds only SeedDesk until config is read off the window thread.
    pub(crate) locations: Vec<NewAppLocation>,
    pub(crate) location: usize,
    pub(crate) location_list: Option<NewAppLocationList>,
    /// Validation refusal from the last Create attempt, cleared on the next edit.
    pub(crate) error: Option<super::notice::Notice>,
}

/// Dropdown state for the location box: keyboard-highlighted row and first visible row when the
/// window clips the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NewAppLocationList {
    pub(crate) highlighted: usize,
    pub(crate) first: usize,
}

impl NewAppLocationList {
    pub(crate) fn highlight(&mut self, highlighted: usize, visible: usize) {
        let visible = visible.max(1);
        self.highlighted = highlighted;
        if highlighted < self.first {
            self.first = highlighted;
        } else if highlighted >= self.first + visible {
            self.first = highlighted + 1 - visible;
        }
    }
}

impl Default for NewAppForm {
    /// Defaults to interactive=true (asking before assuming surprises least; skipping questions is
    /// opt-out) and SeedDesk as location.
    fn default() -> Self {
        Self {
            title: Editor::default(),
            description: Editor::default(),
            description_geometry: std::cell::RefCell::new(crate::DraftGeometryCache::default()),
            description_revision: std::cell::Cell::new(0),
            description_scale: std::cell::Cell::new(1.0),
            description_paint_pending: std::cell::Cell::new(false),
            description_paint_failed: std::cell::Cell::new(false),
            title_history: EditHistory::default(),
            description_history: EditHistory::default(),
            description_column: None,
            description_line_start: None,
            paste_identity: uuid::Uuid::new_v4().simple().to_string(),
            description_scroll: 0,
            focus: NewAppField::default(),
            interactive: true,
            locations: vec![NewAppLocation::SeedDesk],
            location: 0,
            location_list: None,
            error: None,
        }
    }
}

impl NewAppForm {
    pub(crate) fn chosen_location(&self) -> &NewAppLocation {
        self.locations
            .get(self.location)
            .or_else(|| self.locations.first())
            .unwrap_or(&NewAppLocation::SeedDesk)
    }

    /// Replaces offered locations with SeedDesk then repositories, preserving the chosen location
    /// by identity (falling back to SeedDesk if removed) and closing any open list.
    pub(crate) fn offer_repositories(&mut self, repositories: Vec<String>) {
        let chosen = self.chosen_location().clone();
        let mut locations = Vec::with_capacity(repositories.len() + 1);
        locations.push(NewAppLocation::SeedDesk);
        locations.extend(repositories.into_iter().map(NewAppLocation::Repository));
        self.location = locations
            .iter()
            .position(|location| *location == chosen)
            .unwrap_or(0);
        self.locations = locations;
        self.location_list = None;
    }

    pub(crate) fn choose_location(&mut self, index: usize) -> bool {
        if index >= self.locations.len() || index == self.location {
            return false;
        }
        self.location = index;
        true
    }

    pub(crate) fn description_layout(
        &self,
        font: &Font,
        width: i32,
    ) -> std::cell::Ref<'_, crate::DraftGeometry> {
        let changed = self.description_geometry.borrow_mut().prepare_text(
            font,
            self.description.text(),
            &[],
            self.description_revision.get(),
            width,
            crate::new_app_field_text_size(),
            self.description_scale.get(),
        );
        if changed {
            self.description_paint_failed.set(false);
            self.description_paint_pending.set(false);
        }
        std::cell::Ref::map(self.description_geometry.borrow(), |cache| &cache.geometry)
    }
    pub(crate) fn invalidate_description(&self, byte: usize) {
        self.description_revision
            .set(self.description_revision.get().wrapping_add(1));
        self.description_geometry.borrow_mut().invalidate_from(byte);
        self.description_paint_failed.set(false);
        self.description_paint_pending.set(false);
    }
    pub(crate) fn continue_description_loading(&self, font: &Font) -> bool {
        self.description_geometry
            .borrow_mut()
            .advance(font, self.description.text(), &[])
            | self.description_paint_pending.replace(false)
    }

    pub(crate) fn editor(&self, field: NewAppField) -> Option<&Editor> {
        match field {
            NewAppField::Title => Some(&self.title),
            NewAppField::Description => Some(&self.description),
            NewAppField::Location | NewAppField::Interactive | NewAppField::Models => None,
        }
    }

    pub(super) fn editor_mut(&mut self, field: NewAppField) -> Option<&mut Editor> {
        match field {
            NewAppField::Title => Some(&mut self.title),
            NewAppField::Description => Some(&mut self.description),
            NewAppField::Location | NewAppField::Interactive | NewAppField::Models => None,
        }
    }

    pub(crate) fn description_caret_line(&self, lines: &[std::ops::Range<usize>]) -> usize {
        crate::wrapped_caret_line(
            lines,
            self.description.caret_position(),
            self.description_line_start,
        )
    }

    pub(super) fn editing_parts(
        &mut self,
        field: NewAppField,
    ) -> Option<(&mut Editor, &mut EditHistory)> {
        match field {
            NewAppField::Title => Some((&mut self.title, &mut self.title_history)),
            NewAppField::Description => {
                Some((&mut self.description, &mut self.description_history))
            }
            _ => None,
        }
    }

    pub(super) const PASTE_TARGET_PREFIX: &str = "new-app:";

    pub(super) fn paste_target(&self, field: NewAppField) -> String {
        format!(
            "{}{}:{field:?}",
            Self::PASTE_TARGET_PREFIX,
            self.paste_identity
        )
    }

    /// The title becomes a directory identifier; the description is user content.
    pub(super) fn field_limit(field: NewAppField) -> usize {
        match field {
            NewAppField::Title => MAX_NEW_APP_TITLE_BYTES,
            _ => usize::MAX,
        }
    }

    pub(super) fn retained_text_bytes(&self) -> usize {
        self.title
            .retained_text_bytes()
            .saturating_add(self.description.retained_text_bytes())
            .saturating_add(self.title_history.retained_bytes())
            .saturating_add(self.description_history.retained_bytes())
            .saturating_add(self.paste_identity.capacity())
            .saturating_add(
                self.error
                    .as_ref()
                    .map_or(0, super::notice::Notice::retained_bytes),
            )
    }
}

/// Reduces title to a lowercase ASCII alphanumeric slug with single-hyphen separators; returns ""
/// if nothing survives so callers refuse it instead of inventing a directory.
pub(crate) fn app_directory_name(title: &str) -> String {
    let mut name = String::new();
    for character in title.chars() {
        if character.is_ascii_alphanumeric() {
            if name.len() + 1 > MAX_NEW_APP_SLUG_BYTES {
                break;
            }
            name.push(character.to_ascii_lowercase());
        } else if !name.is_empty() && !name.ends_with('-') {
            if name.len() + 1 > MAX_NEW_APP_SLUG_BYTES {
                break;
            }
            name.push('-');
        }
    }
    while name.ends_with('-') {
        name.pop();
    }
    name
}

/// Validation failure for New App submission: reason is the machine identifier and message is shown
/// in the form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewAppRefusal {
    pub(crate) reason: &'static str,
    pub(super) message: String,
}

/// Validates trimmed fields: requires title, description, and a non-empty directory slug (never
/// invented), phrasing errors for the chosen location.
pub(crate) fn new_app_refusal(
    location: &NewAppLocation,
    title: &str,
    directory: &str,
    description: &str,
) -> Option<NewAppRefusal> {
    let place = location.directory_place();
    if title.is_empty() {
        return Some(NewAppRefusal {
            reason: "empty_title",
            message: format!("Give the app a title; it names its directory {place}."),
        });
    }
    if directory.is_empty() {
        return Some(NewAppRefusal {
            reason: "untranslatable_title",
            message: format!(
                "That title leaves no directory name {place}; write it with letters or digits."
            ),
        });
    }
    if description.is_empty() {
        return Some(NewAppRefusal {
            reason: "empty_description",
            message: "Describe the app; the description is what the new chat is asked to build."
                .to_owned(),
        });
    }
    None
}

/// Returns the single opening-prompt sentence controlled by interactive; the resulting chat is
/// otherwise identical and remains user-steerable.
pub(crate) fn new_app_openness_rule(interactive: bool) -> &'static str {
    if interactive {
        "Ask about anything the description leaves genuinely open before building it."
    } else {
        "Do not ask any questions in this run: where the description leaves something open, \
         infer what was meant, make the judgement call yourself, and go with your own \
         recommendation rather than stopping for an answer. Say which calls you made when you \
         report the finished work."
    }
}

/// Destination for a new app: SeedDesk's apps/ or the top of a configured asset repo (by
/// open_worktree name), including empty repos with no commits yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum NewAppLocation {
    #[default]
    SeedDesk,
    Repository(String),
}

impl NewAppLocation {
    pub(crate) fn label(&self) -> &str {
        match self {
            NewAppLocation::SeedDesk => "SeedDesk",
            NewAppLocation::Repository(name) => name,
        }
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self {
            NewAppLocation::SeedDesk => "SeedDesk's own apps",
            NewAppLocation::Repository(_) => "asset repository",
        }
    }

    /// Where the app's directory goes, in the words a refusal uses.
    pub(crate) fn directory_place(&self) -> &'static str {
        match self {
            NewAppLocation::SeedDesk => "under `apps/`",
            NewAppLocation::Repository(_) => "at the top of its repository",
        }
    }

    /// What the diagnostic log records about the choice: which kind of place
    /// it was, never the person's own repository name.
    pub(crate) fn diagnostic_kind(&self) -> &'static str {
        match self {
            NewAppLocation::SeedDesk => "seeddesk",
            NewAppLocation::Repository(_) => "repository",
        }
    }
}

/// Builds the complete New App opening prompt (the sole difference from New Chat), passing
/// title/description verbatim and adding bootstrap instructions for asset/empty repos.
pub(crate) fn new_app_instruction(
    location: &NewAppLocation,
    directory: &str,
    title: &str,
    description: &str,
    interactive: bool,
) -> String {
    let openness = new_app_openness_rule(interactive);
    let apps = seeddesk_core::repository_apps::APPS_DIRECTORY;
    let contract = format!(
        "include `seeddesk-app.toml`, a locked independent Rust \
         Cargo package, and a native Wayland executable whose window app ID is `{directory}`. \
         Use the required `seeddesk-app-ui` button palette and cursor helper, so every button \
         receives the standard hover tint and pointing hand from its shared button state. \
         Choose the renderer before implementing the interface. Use the shared \
         `seeddesk-app-gpu` wgpu/Wayland presenter by default for 3D, video, continuous \
         animation, large canvases, image processing, or similarly parallel work; do not choose \
         CPU rendering merely because the build environment exposes no GPU. Prefer the simpler \
         CPU path for mostly static forms, text, and small input-driven views. \
         The app builds and tests itself: give it its own `Makefile`, which includes SeedDesk's \
         standard app recipe so that it answers `make build` and `make test-all`, and its own \
         `TestJobDefinitions.json` declaring its standard jobs, exactly as `docs/agents/reference/APPS.md` \
         describes."
    );
    match location {
        NewAppLocation::SeedDesk => format!(
            "Please build a new SeedDesk app in this repository.\n\n\
             Put it in the directory `{apps}/{directory}/`: create that directory and keep \
             everything the app is made of inside it. Read `docs/agents/reference/APPS.md` first and satisfy \
             its complete repository-native app contract: {contract} The accepted build must \
             discover and compile it so it appears under My Apps and in global Start-menu \
             search; do not install it through Linux application directories.\n\n\
             Title: {title}\n\n\
             Description:\n{description}\n\n\
             Follow AGENTS.md for how this repository is worked in. {openness} Commit the \
             finished work on this chat's branch, and run `make check`; never use sudo."
        ),
        NewAppLocation::Repository(repository) => format!(
            "Please build a new SeedDesk app in the asset repository `{repository}`, not in \
             SeedDesk itself.\n\n\
             Open this chat's worktree in that repository with the `open_worktree` tool and the \
             repository name `{repository}`, and read the repository's own `AGENTS.md` \
             completely when it has one. Put the app in the directory `{directory}/` at the top \
             of that worktree: create that directory and keep everything the app is made of \
             inside it. The repository may not have a single commit yet, and then its worktree \
             starts empty: give its top the files every asset repository keeps there, exactly as \
             SeedDesk's `scripts/asset_repository.py` writes them for the first app moved into an \
             empty repository — a `.gitignore` naming `target/`, `seeddesk-app-repository.toml` \
             keeping both policies, a short `README.md`, and a `tjm.json` whose entry for \
             `seeddesk-app-repository.toml` names `check-app-{directory}` and \
             `osv-app-{directory}`. A repository that already has those files keeps them, and \
             the new app's two jobs join that entry. Read SeedDesk's `docs/agents/reference/APPS.md` and \
             \"What a repository holds\" in SeedDesk's `docs/agents/reference/ASSET_REPOSITORIES.md` first, and \
             satisfy the complete repository-native app contract: {contract} The app names \
             SeedDesk's crates only from the app interface. Once its work has landed, SeedDesk \
             builds it from the repository and installs it so it appears under My Apps and in \
             global Start-menu search; do not install it through Linux application \
             directories. Change SeedDesk itself only where the app genuinely needs a shared \
             crate extended, in this chat's `SeedDesk` worktree.\n\n\
             Title: {title}\n\n\
             Description:\n{description}\n\n\
             Follow each repository's AGENTS.md for how it is worked in. {openness} Commit the \
             finished work on this chat's branch, and run `make check`; never use sudo."
        ),
    }
}

/// The complete opening is built fallibly; a large description remains in
/// its form if this machine cannot allocate the transport text.
pub(crate) fn try_new_app_instruction(
    location: &NewAppLocation,
    directory: &str,
    title: &str,
    description: &str,
    interactive: bool,
) -> Result<String> {
    let mut instruction = new_app_instruction(location, directory, title, "", interactive);
    let insertion = instruction
        .rfind("Description:\n")
        .context("new app opening has no description field")?
        + "Description:\n".len();
    instruction
        .try_reserve_exact(description.len())
        .context("Not enough memory to prepare the opening; your description is unchanged")?;
    instruction.insert_str(insertion, description);
    Ok(instruction)
}
