//! Mutator Settings Servers page: edits the gate-runner list owned by `crate::gate_runners` without
//! contacting servers directly. Shows per-server status, CPU target, copyable setup/SSH commands
//! (Script opens the root script read-only in Notepad; Install confirms package-removing installs),
//! and the global build-copy toggle.

use super::*;
use crate::gate_runners::{DetailsAnswer, ServerRow, ServerState, ServersReading};
use crate::themed_metric;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ServersPanel {
    pub(crate) reading: Option<ServersReading>,
    /// Deferred reading held while pointer hovers over list, paired with edits_started count.
    pub(crate) waiting: Option<(ServersReading, u64)>,
    /// Edit counters used to discard stale readings begun before the latest edit finished.
    pub(crate) edits_started: u64,
    pub(crate) edits_finished: u64,
    pub(crate) alias_editor: Editor,
    /// Alias of the server whose directory is being edited in the shared field.
    pub(crate) directory_edit: Option<String>,
    pub(crate) directory_editor: Editor,
    /// How far the page is scrolled, in pixels.
    pub(crate) scroll: usize,
    /// The server whose root command is selected, by alias.
    pub(crate) selected_command: Option<String>,
}

impl ServersPanel {
    pub(crate) fn rows(&self) -> &[ServerRow] {
        self.reading
            .as_ref()
            .map_or(&[][..], |reading| reading.rows.as_slice())
    }

    pub(crate) fn field_editor(&self) -> &Editor {
        if self.directory_edit.is_some() {
            &self.directory_editor
        } else {
            &self.alias_editor
        }
    }

    pub(crate) fn field_editor_mut(&mut self) -> &mut Editor {
        if self.directory_edit.is_some() {
            &mut self.directory_editor
        } else {
            &mut self.alias_editor
        }
    }

    pub(crate) fn root_command(&self, row: usize) -> Option<&str> {
        self.rows().get(row).and_then(root_command)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServerControl {
    Page,
    AliasField,
    Add,
    /// Lower or raise a server's CPU target by one step.
    Lower(usize),
    Raise(usize),
    Toggle(usize),
    /// Change the folder on a server that holds SeedDesk's work there, in
    /// the page's field.
    Folder(usize),
    Remove(usize),
    /// The SSH login command a server waits for: a press selects it whole.
    Command(usize),
    Copy(usize),
}

impl ServerControl {
    pub(crate) const fn is_text(self) -> bool {
        matches!(self, Self::AliasField | Self::Command(_))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tone {
    Good,
    Working,
    Attention,
    Problem,
    Quiet,
}

impl Tone {
    fn color(self, theme: &crate::MutatorTheme) -> Color {
        let palette = &theme.palette().settings;
        theme.color(match self {
            Self::Good => palette.server_ready,
            Self::Working => palette.server_working,
            Self::Attention => palette.server_attention,
            Self::Problem => palette.server_problem,
            Self::Quiet => palette.server_disabled,
        })
    }
}

pub(crate) fn server_state_line(row: &ServerRow) -> (String, Tone) {
    if !row.listed.enabled {
        return (panel_text("p0111").to_owned(), Tone::Quiet);
    }
    match &row.readiness {
        None => (panel_text("p0112").to_owned(), Tone::Working),
        Some(readiness) => (
            readiness.state.words().to_owned(),
            match readiness.state {
                ServerState::Ready => Tone::Good,
                ServerState::NeedsSshLogin => Tone::Attention,
                ServerState::Unreachable => Tone::Problem,
            },
        ),
    }
}

pub(crate) fn server_detail_line(row: &ServerRow) -> String {
    let checked = row.readiness.as_ref().map(|readiness| {
        crate::local_broken_down_time(
            u64::try_from(readiness.checked_unix)
                .unwrap_or(0)
                .saturating_mul(1000),
        )
        .map_or_else(String::new, |tm| {
            panel_format(
                "p0113",
                &[
                    ("value0", &format!("{:02}", tm.tm_hour)),
                    ("value1", &format!("{:02}", tm.tm_min)),
                ],
            )
        })
    });
    let detail = match &row.readiness {
        None => panel_text("p0118").to_owned(),
        Some(readiness) => {
            if readiness.state == ServerState::NeedsSshLogin && root_command(row).is_some() {
                panel_text("settings.server_command.ssh_login").to_owned()
            } else {
                let mut parts = Vec::new();
                if let Some(cpus) = readiness.cpus {
                    parts.push(panel_format("p0119", &[("cpus", &format!("{}", cpus))]));
                }
                if let Some(memory) = readiness.memory_bytes {
                    parts.push(panel_format(
                        "p0120",
                        &[("value0", &crate::describe_bytes(memory))],
                    ));
                }
                if let Some(disk) = readiness.free_disk_bytes {
                    parts.push(panel_format(
                        "p0121",
                        &[("value0", &crate::describe_bytes(disk))],
                    ));
                }
                if readiness.state == ServerState::Ready {
                    parts.push(if readiness.vm_jobs {
                        panel_text("p0122").to_owned()
                    } else {
                        panel_text("p0123").to_owned()
                    });
                }
                parts.join(" · ")
            }
        }
    };
    let detail = if row.listed.enabled {
        detail
    } else {
        // A server turned off keeps what its last check found, and is not
        // checked again until it is turned on.
        match &row.readiness {
            None => panel_text("p0125").to_owned(),
            Some(readiness) if detail.is_empty() => {
                panel_format("p0126", &[("value0", readiness.state.words())])
            }
            Some(readiness) => panel_format(
                "p0127",
                &[("value0", readiness.state.words()), ("detail", &detail)],
            ),
        }
    };
    format!("{detail}{}", checked.unwrap_or_default())
}

/// What stops the server and what it lacks, as `SDScheduler` reported them,
/// problems first.
pub(crate) fn server_problem_lines(row: &ServerRow) -> Vec<String> {
    match &row.details {
        DetailsAnswer::Known(details) => details
            .problems
            .iter()
            .chain(&details.notes)
            .cloned()
            .collect(),
        DetailsAnswer::NotYet => Vec::new(),
        // A server turned off is not checked, so the service matters to it
        // only once it is turned on again.
        DetailsAnswer::Unavailable(_) if !row.listed.enabled => Vec::new(),
        DetailsAnswer::Unavailable(reason) if row.readiness.is_none() => {
            vec![panel_format("p0130", &[("reason", reason)])]
        }
        DetailsAnswer::Unavailable(reason) => {
            vec![panel_format("p0131", &[("reason", reason)])]
        }
    }
}

/// The SSH login command the server waits for, which the person runs in their
/// own terminal.
pub(crate) fn root_command(row: &ServerRow) -> Option<&str> {
    match &row.details {
        DetailsAnswer::Known(details) if !details.root_command.trim().is_empty() => {
            Some(details.root_command.as_str())
        }
        _ => None,
    }
}

fn server_row_height(controls_below: bool) -> i32 {
    seeddesk_ui::appearance::metric(if controls_below { 158 } else { 136 })
}
const SERVER_ROW_INSET: i32 = 14;
/// How many of a row's problem lines it shows; a line beyond them says how
/// many more there are.
const SERVER_PROBLEM_LINES: usize = 2;

pub(crate) fn servers_scroll_step() -> i32 {
    themed_metric(|spacing| spacing.settings.servers_scroll_step)
}
fn servers_caption_step(theme: &crate::MutatorTheme) -> i32 {
    let spacing = &theme.spacing().settings;
    theme.metric(spacing.storage_second_caption_baseline)
        - theme.metric(spacing.storage_caption_baseline)
}
/// Where the rows start below the column's top: one caption line further down
/// than on the Worktree storage page, which has two.
fn servers_list_top(theme: &crate::MutatorTheme) -> i32 {
    theme.metric(theme.spacing().settings.storage_list_top) + servers_caption_step(theme)
}
pub(crate) fn servers_captions() -> [&'static str; 3] {
    [
        panel_text("p0143"),
        panel_text("p0144"),
        panel_text("settings.servers.account_reach"),
    ]
}
const SERVERS_FIELD_HEIGHT: i32 = 40;
const SERVERS_BOTTOM_MARGIN: i32 = 28;

/// Every control of one row, and where its lines stand, as the page is
/// scrolled now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ServerRowLayout {
    pub(crate) row: Area,
    pub(crate) lower: Area,
    pub(crate) value: Area,
    pub(crate) raise: Area,
    pub(crate) toggle: Area,
    pub(crate) folder: Area,
    pub(crate) remove: Area,
    pub(crate) command: Area,
    pub(crate) copy: Area,
    /// Where the "CPU target" caption ends, if there is room for it, and
    /// its baseline: beside the stepper, or above it on the alias's line.
    pub(crate) caption_right: Option<i32>,
    pub(crate) caption_baseline: i32,
    pub(crate) alias_right: i32,
    /// The baselines of the alias, the state, the detail and the two
    /// problem lines.
    pub(crate) baselines: [i32; 5],
}

/// Layout of the Servers page below its tabs as a single scrollable column; when everything fits,
/// the alias field and Add button anchor at the window's foot like the Worktree storage page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ServersLayout {
    /// The band the column is shown in, from below the tabs to the window's
    /// bottom edge; nothing outside it is drawn or takes a press.
    pub(crate) viewport: Area,
    top: i32,
    /// Whether a note stands where the rows go: while the list is read, when
    /// it cannot be, and while it is empty.
    pub(crate) note: bool,
    pub(crate) rows: usize,
    rows_top: i32,
    pub(crate) path_field: Area,
    pub(crate) add_button: Area,
    /// Whether a row's controls stand on a line of their own, beneath its
    /// alias, which a narrow window needs; it depends on the window alone.
    pub(crate) controls_below: bool,
    pub(crate) scroll: i32,
    pub(crate) content_height: i32,
    pub(crate) scrollbar: Scrollbar,
}

impl ServersLayout {
    pub(crate) fn row_height(&self) -> i32 {
        server_row_height(self.controls_below)
    }

    pub(crate) fn heading_baseline(&self) -> i32 {
        self.top + themed_metric(|s| s.settings.storage_heading_baseline)
    }

    pub(crate) fn caption_baselines(&self) -> [i32; 3] {
        let theme = mutator_theme();
        let spacing = &theme.spacing().settings;
        let first = theme.metric(spacing.storage_caption_baseline);
        let second = theme.metric(spacing.storage_second_caption_baseline);
        [
            self.top + first,
            self.top + second,
            self.top + second + (second - first),
        ]
    }

    pub(crate) fn note_baseline(&self) -> i32 {
        let theme = mutator_theme();
        self.top + servers_list_top(&theme) + theme.metric(20)
    }

    pub(crate) fn error_baseline(&self) -> i32 {
        self.path_field.y - seeddesk_ui::appearance::metric(12)
    }

    pub(crate) fn max_scroll(&self) -> i32 {
        (self.content_height - self.viewport.height).max(0)
    }

    #[cfg(test)]
    pub(crate) fn shows_whole(&self, area: Area) -> bool {
        area.y >= self.viewport.y && area.y + area.height <= self.viewport.y + self.viewport.height
    }

    fn shows_part(&self, area: Area) -> bool {
        area.y < self.viewport.y + self.viewport.height && area.y + area.height > self.viewport.y
    }

    pub(crate) fn row(&self, index: usize) -> ServerRowLayout {
        let theme = mutator_theme();
        let spacing = &theme.spacing().settings;
        let height = theme.metric(spacing.server_control_height);
        let step_width = theme.metric(spacing.server_step_width);
        let value_width = theme.metric(spacing.server_value_width);
        let toggle_width = theme.metric(spacing.server_toggle_width);
        let remove_width = theme.metric(spacing.server_remove_width);
        let copy_width = theme.metric(spacing.server_copy_width);
        let target_caption_width = theme.metric(spacing.server_target_caption_width);
        let top = self.rows_top
            + i32::try_from(index).unwrap_or(i32::MAX / 2)
                * (self.row_height() + SETTINGS_MOUNT_ROW_GAP);
        let row = Area {
            x: self.viewport.x,
            y: top,
            width: self.viewport.width,
            height: self.row_height(),
        };
        let gap = theme.metric(8);
        let controls_y = top + theme.metric(if self.controls_below { 36 } else { 10 });
        let place = |x: i32, width: i32| Area {
            x,
            y: controls_y,
            width,
            height,
        };
        let stepper = step_width * 2 + value_width + gap;
        let right = row.x + row.width - SERVER_ROW_INSET;
        let (lower, toggle, folder, remove, caption_right, caption_baseline, alias_right) =
            if self.controls_below {
                // Places Disable, Folder, and Remove from the left (shrinking equally if narrow)
                // and keeps the CPU target stepper fixed on the right with its caption on the alias
                // line above.
                let room = (right - stepper - 2 * gap - (row.x + SERVER_ROW_INSET) - 2 * gap) / 3;
                let toggle = place(row.x + SERVER_ROW_INSET, toggle_width.min(room).max(1));
                let folder = place(toggle.x + toggle.width + gap, toggle_width.min(room).max(1));
                let remove = place(folder.x + folder.width + gap, remove_width.min(room).max(1));
                let lower = place(right - stepper, step_width);
                let caption_right = lower.x + stepper;
                (
                    lower,
                    toggle,
                    folder,
                    remove,
                    Some(caption_right),
                    top + theme.metric(26),
                    caption_right - target_caption_width - gap,
                )
            } else {
                let controls_width = stepper + 2 * toggle_width + remove_width + 4 * gap;
                let lower = place(right - controls_width, step_width);
                let toggle = place(lower.x + stepper + gap * 2, toggle_width);
                let folder = place(toggle.x + toggle.width + gap, toggle_width);
                let remove = place(folder.x + folder.width + gap, remove_width);
                let caption_room = lower.x - gap - (row.x + SERVER_ROW_INSET);
                let caption_right = (caption_room >= target_caption_width).then_some(lower.x - gap);
                (
                    lower,
                    toggle,
                    folder,
                    remove,
                    caption_right,
                    controls_y + height / 2 + theme.metric(4),
                    caption_right.map_or(lower.x, |right| right - target_caption_width) - gap,
                )
            };
        let value = place(lower.x + lower.width + gap / 2, value_width);
        let raise = place(value.x + value.width + gap / 2, step_width);
        let metric = seeddesk_ui::appearance::metric;
        // Beneath the alias and the controls: the state, what the server has,
        // then the root command or what stops it.
        let (baselines, command_top, command_height) = if self.controls_below {
            (
                [
                    top + metric(26),
                    top + metric(86),
                    top + metric(104),
                    top + metric(128),
                    top + metric(146),
                ],
                top + metric(114),
                metric(26),
            )
        } else {
            (
                [
                    top + metric(31),
                    top + metric(60),
                    top + metric(80),
                    top + metric(104),
                    top + metric(124),
                ],
                top + metric(94),
                height,
            )
        };
        let copy = Area {
            x: row.x + row.width - SERVER_ROW_INSET - copy_width,
            y: command_top,
            width: copy_width,
            height: command_height,
        };
        ServerRowLayout {
            row,
            lower,
            value,
            raise,
            toggle,
            folder,
            remove,
            command: Area {
                x: row.x + SERVER_ROW_INSET,
                y: command_top,
                width: (copy.x - gap - (row.x + SERVER_ROW_INSET)).max(1),
                height: command_height,
            },
            copy,
            caption_right,
            caption_baseline,
            alias_right,
            baselines,
        }
    }
}

pub(crate) fn servers_layout(
    sidebar: i32,
    width: i32,
    height: i32,
    page_top: i32,
    panel: &ServersPanel,
) -> ServersLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().settings;
    let add_width = theme.metric(spacing.add_width);
    let (content_left, content_width) = manager_content_column(sidebar, width);
    let viewport = Area {
        x: content_left,
        y: page_top,
        width: content_width,
        height: (height - page_top).max(0),
    };
    let controls_below = content_width < theme.metric(560);
    let row_height = server_row_height(controls_below);
    let rows = panel.rows().len();
    let note = panel
        .reading
        .as_ref()
        .is_none_or(|reading| reading.list_error.is_some() || reading.rows.is_empty());
    let rows_offset = servers_list_top(&theme)
        + if note {
            theme.metric(spacing.servers_note_height)
        } else {
            0
        };
    let rows_height = i32::try_from(rows)
        .unwrap_or(i32::MAX / 2)
        .saturating_mul(row_height + SETTINGS_MOUNT_ROW_GAP)
        .saturating_sub(if rows == 0 { 0 } else { SETTINGS_MOUNT_ROW_GAP });
    let field_offset = rows_offset + rows_height + theme.metric(spacing.servers_error_band);
    let content_height = field_offset + SERVERS_FIELD_HEIGHT + SERVERS_BOTTOM_MARGIN;
    let max_scroll = (content_height - viewport.height).max(0);
    let scroll = i32::try_from(panel.scroll)
        .unwrap_or(i32::MAX)
        .clamp(0, max_scroll);
    let top = page_top - scroll;
    let field_y = if max_scroll == 0 {
        height - SERVERS_BOTTOM_MARGIN - SERVERS_FIELD_HEIGHT
    } else {
        top + field_offset
    };
    let path_width = (content_width - add_width - 12).max(80);
    let inset = theme.metric(4);
    ServersLayout {
        viewport,
        top,
        note,
        rows,
        rows_top: top + rows_offset,
        path_field: Area {
            x: content_left,
            y: field_y,
            width: path_width,
            height: SERVERS_FIELD_HEIGHT,
        },
        add_button: Area {
            x: content_left + path_width + 12,
            y: field_y,
            width: add_width,
            height: SERVERS_FIELD_HEIGHT,
        },
        controls_below,
        scroll,
        content_height,
        scrollbar: Scrollbar {
            x: content_left + content_width + theme.metric(12),
            track_top: page_top + inset,
            track_height: (viewport.height - 2 * inset).max(0),
            total: i64::from(content_height),
            visible: i64::from(viewport.height),
            offset: i64::from(scroll),
        },
    }
}

pub(crate) fn servers_target(
    position: (f64, f64),
    layout: &ServersLayout,
    panel: &ServersPanel,
) -> Option<ServerControl> {
    let (x, y) = position;
    if !layout.viewport.contains(x, y) {
        return None;
    }
    if layout.add_button.contains(x, y) {
        return Some(ServerControl::Add);
    }
    if layout.path_field.contains(x, y) {
        return Some(ServerControl::AliasField);
    }
    for index in 0..panel.rows().len() {
        let row = layout.row(index);
        if !row.row.contains(x, y) {
            continue;
        }
        for (area, control) in [
            (row.lower, ServerControl::Lower(index)),
            (row.raise, ServerControl::Raise(index)),
            (row.toggle, ServerControl::Toggle(index)),
            (row.folder, ServerControl::Folder(index)),
            (row.remove, ServerControl::Remove(index)),
        ] {
            if area.contains(x, y) {
                return Some(control);
            }
        }
        if panel.root_command(index).is_some() {
            if row.copy.contains(x, y) {
                return Some(ServerControl::Copy(index));
            }
            if row.command.contains(x, y) {
                return Some(ServerControl::Command(index));
            }
        }
        return None;
    }
    None
}

/// Where one control stands now, for the screen reader and the keyboard
/// ring, and what it is called there.
pub(crate) fn server_control_place(
    control: ServerControl,
    layout: &ServersLayout,
    tabs: &SettingsTabsLayout,
    panel: &ServersPanel,
) -> (String, &'static str, Area) {
    let rows = panel.rows();
    let alias = |index: usize| {
        rows.get(index)
            .map_or_else(String::new, |row| row.listed.alias.clone())
    };
    match control {
        ServerControl::Page => (panel_text("p0132").to_owned(), "button", tabs.servers),
        ServerControl::AliasField => (
            match &panel.directory_edit {
                Some(editing) => {
                    panel_format("settings.server_folder.field", &[("alias", editing)])
                }
                None => panel_text("p0134").to_owned(),
            },
            "text_field",
            layout.path_field,
        ),
        ServerControl::Add => (
            match &panel.directory_edit {
                Some(editing) => panel_format("settings.server_folder.save", &[("alias", editing)]),
                None => panel_text("p0136").to_owned(),
            },
            "button",
            layout.add_button,
        ),
        ServerControl::Lower(index) => (
            panel_format("p0137", &[("value0", &alias(index))]),
            "button",
            layout.row(index).lower,
        ),
        ServerControl::Raise(index) => (
            panel_format("p0138", &[("value0", &alias(index))]),
            "button",
            layout.row(index).raise,
        ),
        ServerControl::Toggle(index) => (
            format!(
                "{} {}",
                if rows.get(index).is_none_or(|row| row.listed.enabled) {
                    panel_text("p0057")
                } else {
                    panel_text("p0070")
                },
                alias(index)
            ),
            "button",
            layout.row(index).toggle,
        ),
        ServerControl::Folder(index) => (
            panel_format(
                "settings.server_folder.named",
                &[
                    ("alias", &alias(index)),
                    (
                        "folder",
                        rows.get(index)
                            .and_then(|row| row.listed.directory.as_deref())
                            .unwrap_or(panel_text("settings.server_folder.default")),
                    ),
                ],
            ),
            "button",
            layout.row(index).folder,
        ),
        ServerControl::Remove(index) => (
            panel_format("p0139", &[("value0", &alias(index))]),
            "button",
            layout.row(index).remove,
        ),
        // Read-only, but a field a press selects and Ctrl+C copies from: a
        // screen reader and the keyboard ring reach it as one.
        ServerControl::Command(index) => (
            panel_format("p0140", &[("value0", &alias(index))]),
            "text_field",
            layout.row(index).command,
        ),
        ServerControl::Copy(index) => (
            panel_format("p0141", &[("value0", &alias(index))]),
            "button",
            layout.row(index).copy,
        ),
    }
}

pub(super) fn server_button(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    label: &str,
    active: bool,
    live: bool,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let size = theme.text(theme.typography().settings.button);
    draw_skinned_button(
        canvas,
        font,
        area,
        &looks::settings::server(active),
        State::REST.disabled(!live),
        area.y + area.height / 2 + theme.metric(5),
        &fit_text_prefix(font, label, (area.width - 8).max(1), size),
        size,
        theme.color(if live {
            palette.button_label
        } else {
            palette.server_button_disabled_label
        }),
    );
}

/// Paint the page below its tabs, `caret` saying whether the alias field
/// shows its caret now.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_servers_settings(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    sidebar: i32,
    settings: &SettingsPanel,
    caret: bool,
    page_top: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let typography = &theme.typography().settings;
    let panel = &settings.servers;
    let layout = servers_layout(sidebar, width, height, page_top, panel);
    let (left, column) = (layout.viewport.x, layout.viewport.width);
    let caption = theme.text(typography.caption);
    let note_color = theme.color(palette.servers_note);
    let error_color = theme.color(palette.error);
    canvas.clipped(layout.viewport, |canvas| {
        draw_text(
            canvas,
            font.heading(),
            left,
            layout.heading_baseline(),
            panel_text("p0142"),
            theme.text(typography.heading),
            theme.color(palette.heading),
        );
        let caption_color = theme.color(palette.caption);
        for (baseline, text) in layout
            .caption_baselines()
            .into_iter()
            .zip(servers_captions())
        {
            draw_fitted_text(
                canvas,
                font,
                left,
                baseline,
                text,
                column,
                caption,
                caption_color,
            );
        }
        let note = match &panel.reading {
            None => Some((panel_text("p0145"), note_color)),
            Some(reading) => match &reading.list_error {
                Some(error) => Some((error.as_str(), error_color)),
                None if reading.rows.is_empty() => Some((panel_text("p0146"), note_color)),
                None => None,
            },
        };
        if let Some((text, color)) = note.filter(|_| layout.note) {
            draw_fitted_text(
                canvas,
                font,
                left,
                layout.note_baseline(),
                text,
                column,
                caption,
                color,
            );
        }
        for (index, row) in panel.rows().iter().enumerate() {
            let place = layout.row(index);
            if layout.shows_part(place.row) {
                render_server_row(canvas, font, &theme, &place, row, panel);
            }
        }
        if let Some(error) = &settings.error {
            draw_fitted_text(
                canvas,
                font,
                left,
                layout.error_baseline(),
                error,
                column,
                caption,
                error_color,
            );
        }
        render_settings_add_bar(
            canvas,
            font,
            &theme,
            layout.path_field,
            layout.add_button,
            panel.field_editor(),
            if panel.directory_edit.is_some() {
                panel_text("settings.server_folder.placeholder")
            } else {
                "builder"
            },
            panel_text(if panel.directory_edit.is_some() {
                "p0060"
            } else {
                "p0032"
            }),
            caret,
        );
    });
    draw_scrollbar(canvas, layout.scrollbar);
}

fn render_server_row(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    place: &ServerRowLayout,
    row: &ServerRow,
    panel: &ServersPanel,
) {
    let palette = &theme.palette().settings;
    let typography = &theme.typography().settings;
    let shape = &theme.shape().settings;
    let room = SERVER_PROBLEM_LINES;
    let area = place.row;
    rounded_rect(
        canvas,
        area.x,
        area.y,
        area.width,
        area.height,
        shape.row,
        theme.color(palette.row),
    );
    let left = area.x + SERVER_ROW_INSET;
    let line_width = (area.width - 2 * SERVER_ROW_INSET).max(1);
    let alias_size = theme.text(typography.server_alias);
    let small = theme.text(typography.server_detail);
    let detail_color = theme.color(palette.server_detail);
    let path_size = theme.text(typography.path);
    let alias = fit_text_prefix(
        font,
        &row.listed.alias,
        (place.alias_right - left).max(1),
        alias_size,
    );
    draw_text(
        canvas,
        font,
        left,
        place.baselines[0],
        &alias,
        alias_size,
        theme.color(if row.listed.enabled {
            palette.server_alias
        } else {
            palette.server_alias_disabled
        }),
    );
    // A folder chosen in place of the default stands after the alias, in
    // whatever room the alias leaves before the controls.
    if let Some(directory) = &row.listed.directory {
        let folder_left =
            left + text_width(font, &alias, alias_size).ceil() as i32 + theme.metric(10);
        let room = place.alias_right - folder_left;
        if room > theme.metric(24) {
            draw_fitted_text(
                canvas,
                font,
                folder_left,
                place.baselines[0],
                directory,
                room,
                small,
                detail_color,
            );
        }
    }
    if let Some(right) = place.caption_right {
        draw_text_right_aligned(
            canvas,
            font,
            right,
            place.caption_baseline,
            panel_text("p0147"),
            theme.text(typography.server_target_caption),
            theme.color(palette.server_target_caption),
        );
    }
    let target = row.listed.cpu_target_percent;
    server_button(
        canvas,
        font,
        place.lower,
        "−",
        false,
        target > crate::gate_runners::MIN_CPU_TARGET_PERCENT,
    );
    draw_centered_text(
        canvas,
        font,
        place.value.x + place.value.width / 2,
        place.value.y + place.value.height / 2 + theme.metric(5),
        &format!("{target} %"),
        path_size,
        theme.color(palette.readout),
    );
    server_button(canvas, font, place.raise, "+", false, target < 100);
    server_button(
        canvas,
        font,
        place.toggle,
        panel_text(if row.listed.enabled { "p0057" } else { "p0070" }),
        !row.listed.enabled,
        true,
    );
    server_button(
        canvas,
        font,
        place.folder,
        panel_text("settings.server_folder.button"),
        panel.directory_edit.as_deref() == Some(row.listed.alias.as_str()),
        true,
    );
    server_button(canvas, font, place.remove, panel_text("p0030"), false, true);

    let (state, tone) = server_state_line(row);
    draw_fitted_text(
        canvas,
        font,
        left,
        place.baselines[1],
        &state,
        line_width,
        theme.text(typography.server_state),
        tone.color(theme),
    );
    draw_fitted_text(
        canvas,
        font,
        left,
        place.baselines[2],
        &server_detail_line(row),
        line_width,
        small,
        detail_color,
    );
    if let Some(command) = root_command(row) {
        let box_area = place.command;
        rounded_rect(
            canvas,
            box_area.x,
            box_area.y,
            box_area.width,
            box_area.height,
            shape.command_box,
            theme.color(palette.command_box),
        );
        let text = fit_text_prefix(font, command, (box_area.width - 20).max(1), path_size);
        let text_left = box_area.x + 10;
        if panel.selected_command.as_deref() == Some(row.listed.alias.as_str()) {
            fill_selection(
                canvas,
                text_left - 2,
                box_area.y + 5,
                text_width(font, &text, path_size).round() as i32 + 4,
                box_area.height - 10,
            );
        }
        draw_text(
            canvas,
            font,
            text_left,
            box_area.y + box_area.height / 2 + theme.metric(5),
            &text,
            path_size,
            theme.color(palette.command),
        );
        server_button(canvas, font, place.copy, panel_text("p0149"), false, true);
    } else {
        let lines = server_problem_lines(row);
        let problems = match &row.details {
            DetailsAnswer::Known(details) => details.problems.len(),
            DetailsAnswer::NotYet | DetailsAnswer::Unavailable(_) => lines.len(),
        };
        for (slot, line) in lines.iter().take(room).enumerate() {
            let more = if slot + 1 == room && lines.len() > room {
                panel_format("p0150", &[("value0", &format!("{}", lines.len() - room))])
            } else {
                String::new()
            };
            let more_width = text_width(font, &more, small).ceil() as i32;
            let shown = fit_text_prefix(font, line, (line_width - more_width).max(1), small);
            draw_text(
                canvas,
                font,
                left,
                place.baselines[3 + slot],
                &format!("{shown}{more}"),
                small,
                theme.color(if slot < problems {
                    palette.server_problem_line
                } else {
                    palette.server_note_line
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests;
