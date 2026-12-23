use super::*;
#[cfg(test)]
use crate::themed_metric;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};

pub(crate) const CHANGED_FILES_CARD_MAX_WIDTH: i32 = 860;
const CHANGED_FILES_CARD_MAX_HEIGHT: i32 = 620;
const CHANGED_FILES_MARGIN: i32 = 24;
/// A row of a card that says who wrote each file: the file's own line, as
/// tall as a row of any other card, and the line naming its writers under it.
#[cfg(test)]
pub(crate) fn changed_files_attributed_row_height() -> i32 {
    themed_metric(|spacing| spacing.overlays.changed_files_attributed_row_height)
}
/// Snapshot of changed files taken when the panel opens; kept static while open so concurrent agent
/// writes to the worktree do not renumber rows under the pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChangedFilesPanel {
    /// The chat this list was taken for, held by identity because the list it
    /// belongs to is free to move while the card stands.
    pub(crate) chat: String,
    /// The commit the chat's work is counted from: where its branch began.
    /// A file nothing else reached is diffed against this.
    pub(crate) floor: String,
    /// How many commits of its own the chat has made since then.
    pub(crate) commits: usize,
    /// What the list is of, in prose, which the card says over it.
    pub(crate) against: String,
    pub(crate) files: Vec<ChangedFile>,
    /// The asset repository worktrees the listed files may be in, which a
    /// file's diff is read from.
    pub(crate) repositories: Vec<crate::frontend::ChangedFilesRepository>,
    /// Where a SeedDesk file's diff is read from when that is not the chat's
    /// worktree: the canonical repository, for the incoming changes of an
    /// official update the chat has not run yet.
    pub(crate) source: Option<std::path::PathBuf>,
    /// Which chat of a coordinator's tree wrote each listed file, on a
    /// coordinator's card; `None` on every other card.
    pub(crate) authors: Option<crate::frontend::ChangedFilesAuthors>,
    /// The newest matching delivery waits while a text sweep is held.
    pub(crate) pending_authors: Option<crate::frontend::ChangedFilesAuthors>,
    pub(crate) scroll: usize,
    pub(crate) highlighted: usize,
    /// The bounded worker is still reading this chat's worktree. A real card
    /// replaces this placeholder atomically when its result is adopted.
    pub(crate) loading: bool,
    /// Active text selection; a press only begins sweeping once pointer travel spans a character,
    /// so releasing without selecting still opens the row.
    pub(crate) selection: Option<LineSelection>,
}

impl ChangedFilesPanel {
    pub(crate) fn loading(chat: String) -> Self {
        Self {
            chat,
            floor: String::new(),
            commits: 0,
            against: String::new(),
            files: Vec::new(),
            repositories: Vec::new(),
            source: None,
            authors: None,
            pending_authors: None,
            scroll: 0,
            highlighted: 0,
            loading: true,
            selection: None,
        }
    }

    pub(crate) fn no_worktree(chat: String) -> Self {
        Self {
            against: panel_text("p0796").to_owned(),
            loading: false,
            ..Self::loading(chat)
        }
    }

    pub(crate) fn heading(&self) -> String {
        match (self.loading, self.files.len()) {
            (true, _) => panel_text("p0797").to_owned(),
            (false, 1) => panel_text("p0798").to_owned(),
            (false, files) => panel_format("p0799", &[("files", &format!("{}", files))]),
        }
    }

    /// The lines every listed file adds and removes together, or `None` while
    /// the list is being read and where no listed file has lines to count.
    pub(crate) fn total_lines(&self) -> Option<crate::frontend::ChangedLines> {
        self.files
            .iter()
            .filter_map(|file| file.lines)
            .reduce(|total, lines| crate::frontend::ChangedLines {
                added: total.added.saturating_add(lines.added),
                removed: total.removed.saturating_add(lines.removed),
            })
    }

    pub(crate) fn subtitle(&self) -> String {
        // What needs a second look on a coordinator's card goes first, where
        // a subtitle too long for the card still shows it.
        let against = match self
            .authors
            .as_ref()
            .and_then(crate::frontend::describe_attribution)
        {
            Some(attribution) => format!("{attribution} · {}", self.against),
            None => self.against.clone(),
        };
        if self.loading {
            panel_text("p0801").to_owned()
        } else if self.files.is_empty() {
            against
        } else {
            panel_format("p0802", &[("against", &against)])
        }
    }

    #[cfg(test)]
    pub(crate) fn file_authors(&self) -> Option<&[crate::frontend::FileAuthors]> {
        self.authors.as_ref()?.files()
    }

    pub(crate) fn writers_line(
        &self,
        position: usize,
    ) -> Option<std::borrow::Cow<'_, crate::frontend::FileAuthors>> {
        use crate::frontend::{ChangedFilesAuthors, FileAuthors};
        match self.authors.as_ref()? {
            ChangedFilesAuthors::Reading { .. } => (position < self.files.len())
                .then(|| std::borrow::Cow::Owned(FileAuthors::reading())),
            ChangedFilesAuthors::Read(files) => files.get(position).map(std::borrow::Cow::Borrowed),
            ChangedFilesAuthors::Unavailable(_) => (position < self.files.len())
                .then(|| std::borrow::Cow::Owned(FileAuthors::unavailable())),
        }
    }

    /// Returns 2 lines per file when attribution is present (reserved immediately from list open),
    /// else 1.
    pub(crate) fn lines_per_file(&self) -> usize {
        if self.authors.is_some() {
            2
        } else {
            1
        }
    }

    pub(crate) fn file_line(&self, index: usize) -> Option<(usize, usize)> {
        let offset = index.checked_sub(CHANGED_FILES_FIRST_ROW_LINE)?;
        let per_file = self.lines_per_file();
        let position = offset / per_file;
        (position < self.files.len()).then_some((position, offset % per_file))
    }

    pub(crate) fn first_line_of(&self, position: usize) -> usize {
        position
            .saturating_mul(self.lines_per_file())
            .saturating_add(CHANGED_FILES_FIRST_ROW_LINE)
    }

    pub(crate) fn text_lines(&self) -> usize {
        self.files
            .len()
            .saturating_mul(self.lines_per_file())
            .saturating_add(CHANGED_FILES_FIRST_ROW_LINE)
    }

    /// Scrolls just enough to keep the highlighted row visible, clamped so the card never shows
    /// blank rows past the end of the list.
    pub(crate) fn reveal_highlighted(&mut self, visible: usize) {
        self.scroll = self
            .scroll
            .min(self.highlighted)
            .max(self.highlighted.saturating_sub(visible.saturating_sub(1)))
            .min(self.files.len().saturating_sub(visible));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChangedFilesLayout {
    pub(crate) card: Area,
    /// The band the rows are drawn in, which is also what a press outside the
    /// rows but inside the card lands in and does nothing.
    pub(crate) list: Area,
    pub(crate) row_height: i32,
}

pub(crate) fn changed_files_layout(sidebar: i32, width: u32, height: u32) -> ChangedFilesLayout {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let content_left = sidebar;
    let content_width = width.saturating_sub(content_left).max(1);
    let card_width = content_width
        .saturating_sub(CHANGED_FILES_MARGIN * 2)
        .clamp(1, CHANGED_FILES_CARD_MAX_WIDTH);
    let card_height = height
        .saturating_sub(CHANGED_FILES_MARGIN * 2)
        .clamp(1, CHANGED_FILES_CARD_MAX_HEIGHT);
    let card = Area {
        x: content_left + (content_width - card_width) / 2,
        y: ((height - card_height) / 2).max(0),
        width: card_width,
        height: card_height,
    };
    let theme = mutator_theme();
    let spacing = &theme.spacing().overlays;
    let list_top = theme
        .metric(spacing.changed_files_list_top)
        .min(card.height);
    ChangedFilesLayout {
        card,
        list: Area {
            x: card.x + CHANGED_FILES_PADDING,
            y: card.y + list_top,
            width: card.width.saturating_sub(CHANGED_FILES_PADDING * 2).max(1),
            height: card
                .height
                .saturating_sub(list_top + CHANGED_FILES_PADDING)
                .max(0),
        },
        row_height: theme.metric(spacing.changed_files_row_height),
    }
}

impl ChangedFilesLayout {
    pub(crate) fn for_panel(self, panel: &ChangedFilesPanel) -> Self {
        let theme = mutator_theme();
        let spacing = &theme.spacing().overlays;
        Self {
            row_height: theme.metric(if panel.lines_per_file() > 1 {
                spacing.changed_files_attributed_row_height
            } else {
                spacing.changed_files_row_height
            }),
            ..self
        }
    }

    /// How many rows the card shows at once, which is what its wheel, its
    /// paging keys, and its scrollbar all measure in.
    pub(crate) fn visible_rows(&self) -> usize {
        usize::try_from(self.list.height / self.row_height.max(1))
            .unwrap_or(0)
            .max(1)
    }

    /// Where the `row`th row on screen is drawn, counted from the first one
    /// the card is showing rather than from the first one it holds.
    pub(crate) fn row_area(&self, row: usize) -> Area {
        Area {
            x: self.list.x,
            y: self.list.y + i32::try_from(row).unwrap_or(i32::MAX) * self.row_height,
            width: self.list.width,
            height: self.row_height,
        }
    }

    /// Maps a pointer press to a list file index; checks the list band bounds first so short cards
    /// never match rows past their bottom edge.
    pub(crate) fn file_at(
        &self,
        position: (f64, f64),
        scroll: usize,
        files: usize,
    ) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() || !self.list.contains(x, y) {
            return None;
        }
        let drawn = self.visible_rows().min(files.saturating_sub(scroll));
        (0..drawn)
            .find(|row| self.row_area(*row).contains(x, y))
            .map(|row| scroll + row)
    }

    pub(crate) fn scrollbar(&self, files: usize, scroll: usize) -> Scrollbar {
        Scrollbar {
            x: self.list.x + self.list.width - scrollbar_width(),
            track_top: self.list.y,
            track_height: self.list.height.max(0),
            total: i64::try_from(files).unwrap_or(i64::MAX),
            visible: i64::try_from(self.visible_rows()).unwrap_or(i64::MAX),
            offset: i64::try_from(scroll).unwrap_or(i64::MAX),
        }
    }
}
