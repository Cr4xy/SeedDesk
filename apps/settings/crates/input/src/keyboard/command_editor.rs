//! Custom-command editor dialog using the shared `dialog` panel.
//! The desktop owns shell validation, storage, and shortcut/Start registration; this UI only
//! submits raw input and displays errors.
use crate::keyboard::{
    app::{App, Target},
    geom::Rect,
    shortcuts::Row,
    theme,
    widget::{Hierarchy, WidgetSource},
};
use crate::localization::text as t;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_drawing::{canvas::Canvas, text::Align};
use seeddesk_app_widgets::controls::{self, CheckBoxStyle, Look};
use seeddesk_app_widgets::dialog::{self, Button, Content, DialogStyle};
use seeddesk_app_widgets::field::Field;

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const ACTION: WidgetSource = widget_source!(Action);
pub const DRAW: WidgetSource = widget_source!(Draw);

/// Longer names than this are cut by the desktop's own bound anyway.
const NAME_LIMIT: usize = 200;
/// One command line; a script is the place for anything longer.
const COMMAND_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Name,
    Command,
}

#[derive(Clone, Debug)]
pub struct Editor {
    pub id: Option<String>,
    pub name: Field,
    pub command: Field,
    pub terminal: bool,
    pub focus: Part,
    pub pending: bool,
    pub complaint: Option<String>,
}

impl Editor {
    #[must_use]
    pub fn new() -> Self {
        Self {
            id: None,
            name: Field::new("").with_limit(NAME_LIMIT),
            command: Field::new("").with_limit(COMMAND_LIMIT),
            terminal: false,
            focus: Part::Name,
            pending: false,
            complaint: None,
        }
    }

    #[must_use]
    pub fn for_row(row: &Row) -> Self {
        let mut editor = Self::new();
        editor.id = Some(row.id.clone());
        editor.name.set(row.description.as_str());
        editor.command.set(row.command.as_str());
        editor.terminal = row.terminal;
        editor
    }

    pub fn field(&self, part: Part) -> &Field {
        match part {
            Part::Name => &self.name,
            Part::Command => &self.command,
        }
    }

    pub fn field_mut(&mut self, part: Part) -> &mut Field {
        match part {
            Part::Name => &mut self.name,
            Part::Command => &mut self.command,
        }
    }

    #[must_use]
    pub fn operation(&self) -> &'static str {
        if self.id.is_some() {
            "edit-command"
        } else {
            "add-command"
        }
    }

    fn title(&self) -> &'static str {
        if self.id.is_some() {
            t("Edit command")
        } else {
            t("Add command")
        }
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct Placed {
    pub frame: dialog::Placed,
    pub name_label: Rect,
    pub name: Rect,
    pub name_text: Rect,
    pub command_label: Rect,
    pub command: Rect,
    pub command_text: Rect,
    pub terminal: Rect,
}

impl Placed {
    /// Returns the outer field box and inner text rect for `part`.
    #[must_use]
    pub fn field(&self, part: Part) -> (Rect, Rect) {
        match part {
            Part::Name => (self.name, self.name_text),
            Part::Command => (self.command, self.command_text),
        }
    }
}

fn answers(editor: &Editor) -> [Button<'static>; 2] {
    [
        Button::new(t("Save"), Look::Primary).enabled(!editor.pending),
        Button::plain(t("Cancel")),
    ]
}

fn row_gap() -> i32 {
    seeddesk_ui::appearance::metric(8)
}

fn spec<'a>(editor: &'a Editor, answers: &'a [Button<'a>]) -> dialog::Spec<'a> {
    dialog::Spec::new(
        editor.title(),
        t("A command starts one program directly, without a shell. It is listed in Start, and you can give it a shortcut here."),
        answers,
    )
    .complaint(editor.complaint.as_deref())
    .note(editor.pending.then(|| t("Saving the command…")))
    .content(Content::exactly(
        theme::field_height() * 3 + row_gap() * 2,
    ))
    // Room for a two-line refusal from the start, so the boxes and the
    // answers do not move when the desktop explains one.
    .steady(2)
}

#[must_use]
pub fn layout(app: &App, editor: &Editor) -> Placed {
    let answers = answers(editor);
    let frame = dialog::layout(
        Rect::new(0, 0, app.width, app.height),
        &app.text,
        &spec(editor, &answers),
        &DialogStyle::standard(),
    );
    let content = frame.content;
    let height = theme::field_height();
    let label_width = seeddesk_ui::appearance::metric(110).min(content.width / 3);
    let row = |index: i32| {
        Rect::new(
            content.x,
            content.y + index * (height + row_gap()),
            content.width,
            height,
        )
    };
    let split = |row: Rect| {
        let (label, field) = row.split_left(label_width);
        (
            label.split_right(theme::role_gap()).0,
            field,
            field.inset_xy(theme::role_field_padding(), 0),
        )
    };
    let (name_label, name, name_text) = split(row(0));
    let (command_label, command, command_text) = split(row(1));
    let terminal = row(2);
    let terminal = Rect::new(
        command.x,
        terminal.y,
        (terminal.right() - command.x).max(0),
        terminal.height,
    );
    Placed {
        frame,
        name_label,
        name,
        name_text,
        command_label,
        command,
        command_text,
        terminal,
    }
}

/// Hit-tests the modal editor; blocks pointer targets behind it while open.
#[must_use]
pub fn target(app: &App, editor: &Editor, x: f64, y: f64) -> Option<Target> {
    let placed = layout(app, editor);
    match placed.frame.button_at(x, y) {
        Some(0) => return Some(Target::CommandSave),
        Some(_) => return Some(Target::CommandCancel),
        None => {}
    }
    if placed.name.holds(x, y) {
        Some(Target::CommandField(Part::Name))
    } else if placed.command.holds(x, y) {
        Some(Target::CommandField(Part::Command))
    } else if placed.terminal.holds(x, y) {
        Some(Target::CommandTerminal)
    } else {
        None
    }
}

pub fn draw(canvas: &mut Canvas, app: &App, editor: &Editor) {
    let placed = layout(app, editor);
    let answers = answers(editor);
    dialog::paint(
        canvas,
        &app.text,
        &placed.frame,
        &spec(editor, &answers),
        &DialogStyle::standard(),
        |index| {
            if index == 0 {
                app.button_state(Target::CommandSave, !editor.pending)
            } else {
                app.button_state(Target::CommandCancel, true)
            }
        },
    );
    let mut b = super::paint::Brush::new(canvas, &app.text);
    for (label, words, part, hint) in [
        (
            placed.name_label,
            t("Name"),
            Part::Name,
            t("For example: Start work"),
        ),
        (
            placed.command_label,
            t("Command"),
            Part::Command,
            t("For example: firefox --new-window https://example.org"),
        ),
    ] {
        b.draw(
            label,
            Align::Right,
            words,
            theme::text_size(),
            theme::role_text_muted(),
        );
        let (area, text) = placed.field(part);
        b.field(
            area,
            text,
            editor.field(part),
            app.searching && editor.focus == part,
            hint,
        );
    }
    controls::styled_check_box(
        b.canvas,
        b.text,
        placed.terminal,
        t("Run in a terminal"),
        editor.terminal,
        app.button_state(Target::CommandTerminal, !editor.pending),
        &CheckBoxStyle::standard(),
    );
}

pub fn inspect(app: &App, editor: &Editor, nodes: &mut Hierarchy, x: f64, y: f64) {
    let placed = layout(app, editor);
    let answers = answers(editor);
    if dialog::inspect(
        nodes,
        &placed.frame,
        &spec(editor, &answers),
        x,
        y,
        &[DEFINITION, DRAW],
        &[DEFINITION, DRAW, ACTION],
    ) {
        return;
    }
    for (part, label) in [(Part::Name, t("Name")), (Part::Command, t("Command"))] {
        let (area, _) = placed.field(part);
        if area.holds(x, y) {
            nodes.push_rect(label, "text-field", true, area, &[DEFINITION, DRAW, ACTION]);
            return;
        }
    }
    if placed.terminal.holds(x, y) {
        nodes.push_rect(
            t("Run in a terminal"),
            "check-box",
            !editor.pending,
            placed.terminal,
            &[DEFINITION, DRAW, ACTION],
        );
    }
}
