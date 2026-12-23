//! Account page view: layout, painting, hit-testing, and accessibility read one element list so
//! geometry never drifts. Password field omits text and length; Continue names the exact dialog
//! prompt identity.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::{self, Align, Text};
use seeddesk_app_drawing::widget::{
    build_id, Hierarchy, WidgetInspectionPayload, WidgetInteractionState, WidgetInventoryNode,
    WidgetInventoryPayload, WidgetSource, WidgetValue, MAX_INVENTORY_NODES,
};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_ui::inventory::{ModalState, WorkSnapshot, WorkState};
use seeddesk_app_widgets::controls::{self, FieldStyle, Look, BUTTON_DRAW};
use seeddesk_app_widgets::dialog::{self, Button, Content, DialogStyle, Spec};
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar;

use super::app::{shown, App, Target, PASSWORD_CHANGED};
use super::model::WorkStatus;
use super::password::Outcome;
use crate::service_locale as loc;

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const DRAW: WidgetSource = widget_source!(Draw);
const SOURCES: [WidgetSource; 2] = [DEFINITION, DRAW];
const BUTTON_SOURCES: [WidgetSource; 2] = [DEFINITION, BUTTON_DRAW];

pub const DIALOG_TITLE: &str = "Change password";
pub const PAGE_LABEL: &str = "Account";
pub const PAGE_ID: &str = "account-page";
pub const DIALOG_ID: &str = "account-password";
pub const PROMPT_NAMESPACE: &str = "account.password.prompt";

const PASSWORD_EXPLAINED: &str = "Your account password is the one you sign in and unlock this desktop with, and the one your system asks for before changes that need your permission. Changing it here runs your system's own password program: SeedDesk shows its questions and passes on your answers, and keeps none of them.";
const KEYRINGS_EXPLAINED: &str = "Keyrings store saved passwords and other secrets. Manage their passwords on the Keyrings page. Your system may also synchronize a keyring password when your account password changes.";
const DIALOG_EXPLAINED: &str =
    "Answer each question your system's password program asks. Your answers are not shown, kept or copied.";

pub fn body_size() -> f32 {
    seeddesk_control_ui::theme::body_pixels()
}
pub fn heading_size() -> f32 {
    seeddesk_control_ui::theme::heading_pixels()
}
fn metric(pixels: i32) -> i32 {
    seeddesk_ui::appearance::metric(pixels)
}
fn margin() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.spacing.settings.form_margin)
}
pub fn field_style() -> FieldStyle {
    crate::theme::field(body_size())
}
fn field_height(text: &Text) -> i32 {
    text.line_height(body_size()) + metric(12)
}
fn field_content_area(area: Rect) -> Rect {
    area.inset_xy(metric(8), metric(4))
}

pub fn label(app: &App, target: Target) -> &'static str {
    loc::text(match target {
        Target::ChoosePicture => "Choose picture…",
        Target::RemovePicture => "Remove picture",
        Target::SavePicture => "Save picture",
        Target::DiscardPicture => "Discard picture",
        Target::Name => "Full name",
        Target::SaveName => "Save name",
        Target::DiscardName => "Discard name",
        Target::ChangePassword => "Change password…",
        Target::Status => return app.status_action().unwrap_or(loc::text("Dismiss")),
        Target::Response => "Response",
        Target::Continue => "Continue",
        Target::Cancel if app.dialog_finished() => "Close",
        Target::Cancel => "Cancel",
    })
}

const fn look(target: Target) -> Look {
    match target {
        Target::Continue | Target::SavePicture | Target::SaveName => Look::Primary,
        _ => Look::Plain,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ink {
    Heading,
    Strong,
    Body,
    Muted,
    Error,
}

impl Ink {
    fn colour(self) -> u32 {
        match self {
            Self::Heading | Self::Strong => crate::theme::role_text_strong(),
            Self::Body => crate::theme::role_text(),
            Self::Muted => crate::theme::role_text_muted(),
            Self::Error => crate::theme::role_text_error(),
        }
    }

    const fn role(self) -> &'static str {
        match self {
            Self::Heading => "heading",
            Self::Error => "status",
            _ => "text",
        }
    }
}

enum Kind {
    Text { text: String, size: f32, ink: Ink },
    Picture,
    Field { target: Target, hint: &'static str },
    Button(Target),
}

struct Element {
    area: Rect,
    kind: Kind,
}

impl Element {
    fn target(&self) -> Option<Target> {
        match self.kind {
            Kind::Field { target, .. } | Kind::Button(target) => Some(target),
            Kind::Text { .. } | Kind::Picture => None,
        }
    }

    fn describe<'a>(&'a self, app: &App) -> (&'a str, &'static str, bool, &'static [WidgetSource]) {
        match &self.kind {
            Kind::Text { text, ink, .. } => (text.as_str(), ink.role(), false, &SOURCES),
            Kind::Picture => (loc::text("Account picture"), "image", false, &SOURCES),
            Kind::Field { target, .. } => (
                label(app, *target),
                "text-field",
                app.enabled(*target),
                &SOURCES,
            ),
            Kind::Button(target) => (
                label(app, *target),
                "button",
                app.enabled(*target),
                &BUTTON_SOURCES,
            ),
        }
    }
}

struct DialogLayout {
    message: String,
    complaint: Option<String>,
    note: Option<&'static str>,
    targets: &'static [Target],
    buttons: Vec<Button<'static>>,
    focused: Option<usize>,
    content: Content,
    placed: dialog::Placed,
    prompt: Rect,
    prompt_lines: Vec<(Rect, String)>,
    field: Rect,
}

impl DialogLayout {
    fn spec(&self) -> Spec<'_> {
        spec_for(
            &self.message,
            self.complaint.as_deref(),
            self.note,
            &self.buttons,
            self.focused,
            self.content,
        )
    }

    fn button_rects(&self) -> impl Iterator<Item = (Target, Rect)> + '_ {
        self.targets
            .iter()
            .copied()
            .zip(self.placed.buttons.iter().copied())
    }
}

fn spec_for<'a>(
    message: &'a str,
    complaint: Option<&'a str>,
    note: Option<&'a str>,
    buttons: &'a [Button<'a>],
    focused: Option<usize>,
    content: Content,
) -> Spec<'a> {
    Spec::new(loc::text(DIALOG_TITLE), message, buttons)
        .complaint(complaint)
        .note(note)
        .content(content)
        .focused(focused)
        .steady(3)
}

/// Where everything on the page is, already scrolled.
pub struct Layout {
    pub scroll: i32,
    pub content_height: i32,
    pub scrollbar_track: Rect,
    elements: Vec<Element>,
    /// Where the page says why the typed name cannot be saved.
    pub name_error: Option<Rect>,
    dialog: Option<DialogLayout>,
}

impl Layout {
    fn interactive(&self) -> impl Iterator<Item = (Target, Rect)> + '_ {
        let dialog = self
            .dialog
            .as_ref()
            .map(|d| std::iter::once((Target::Response, d.field)).chain(d.button_rects()));
        let page = self.dialog.is_none().then(|| {
            self.elements
                .iter()
                .filter_map(|el| Some((el.target()?, el.area)))
        });
        dialog
            .into_iter()
            .flatten()
            .chain(page.into_iter().flatten())
    }

    /// The control under one point, never one hidden behind the dialog.
    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        self.interactive()
            .find(|(_, area)| area.holds(x, y))
            .map(|(target, _)| target)
    }

    pub fn area(&self, target: Target) -> Option<Rect> {
        self.interactive()
            .find(|(one, _)| *one == target)
            .map(|(_, area)| area)
    }

    /// The page's full-name box, even when obscured by the password dialog.
    #[cfg(test)]
    pub fn name_field(&self) -> Rect {
        self.elements
            .iter()
            .find(|el| el.target() == Some(Target::Name))
            .expect("account page lays out the full-name box")
            .area
    }

    pub fn unscrolled(&self, target: Target) -> Option<Rect> {
        self.area(target).map(|area| area.offset(0, self.scroll))
    }

    pub fn field_content(&self, target: Target) -> Option<Rect> {
        target
            .is_field()
            .then(|| self.area(target).map(field_content_area))
            .flatten()
    }

    pub fn extent(&self, height: i32) -> Extent {
        Extent::pixels(self.content_height, height)
    }
}

struct Column<'a> {
    app: &'a App,
    x: i32,
    width: i32,
    y: i32,
    elements: Vec<Element>,
}

impl<'a> Column<'a> {
    fn push(&mut self, area: Rect, kind: Kind) {
        self.elements.push(Element { area, kind });
    }

    fn heading(&mut self, words: &str) {
        let size = heading_size();
        let height = self.app.text.line_height(size);
        self.push(
            Rect::new(self.x, self.y, self.width, height),
            Kind::Text {
                text: words.to_owned(),
                size,
                ink: Ink::Heading,
            },
        );
        self.y += height + metric(8);
    }

    fn paragraph_at(&mut self, sentence: &str, x: i32, mut y: i32, width: i32, ink: Ink) -> i32 {
        let size = body_size();
        let height = self.app.text.line_height(size);
        for words in text::wrap(&self.app.text, sentence, width.max(1), size) {
            self.push(
                Rect::new(x, y, width, height),
                Kind::Text {
                    text: words,
                    size,
                    ink,
                },
            );
            y += height;
        }
        y
    }

    fn paragraph(&mut self, sentence: &str, ink: Ink, after: i32) {
        self.y = self.paragraph_at(sentence, self.x, self.y, self.width, ink) + after;
    }

    fn buttons(&mut self, targets: &[Target], after: i32) {
        let height = self.app.text.line_height(body_size()) + metric(14);
        let gap = metric(8);
        let (mut left, mut y) = (self.x, self.y);
        for &target in targets {
            let wanted = (self.app.text.measure(label(self.app, target), body_size()) + metric(28))
                .max(metric(88))
                .min(self.width.max(1));
            if left > self.x && left + wanted > self.x + self.width {
                left = self.x;
                y += height + gap;
            }
            self.push(Rect::new(left, y, wanted, height), Kind::Button(target));
            left += wanted + gap;
        }
        self.y = y + height + after;
    }
}

fn build(app: &App) -> Layout {
    let state = app.state();
    let x = margin();
    let width = (app.width - margin() * 2 - metric(12))
        .min(metric(640))
        .max(1);
    let (gap, group) = (metric(8), metric(24));
    let body = app.text.line_height(body_size());
    let mut col = Column {
        app,
        x,
        width,
        y: margin(),
        elements: Vec::new(),
    };

    col.heading(loc::text("Picture"));
    let edge = metric(96);
    col.push(Rect::new(x, col.y, edge, edge), Kind::Picture);
    let beside = edge + metric(16);
    let (words_x, mut words, words_width) = if width - beside >= metric(160) {
        (x + beside, col.y, width - beside)
    } else {
        (x, col.y + edge + gap, width)
    };
    let name = app.display_name();
    if !name.is_empty() {
        col.push(
            Rect::new(words_x, words, words_width, body),
            Kind::Text {
                text: name,
                size: body_size(),
                ink: Ink::Strong,
            },
        );
        words += body + metric(4);
    }
    if let Some(login) = state.username() {
        words = col.paragraph_at(
            &loc::format("Signed in as {login}", &[("login", login)]),
            words_x,
            words,
            words_width,
            Ink::Muted,
        ) + metric(4);
    }
    words = col.paragraph_at(app.picture_note(), words_x, words, words_width, Ink::Muted);
    col.y = (col.y + edge).max(words) + gap * 2;
    col.buttons(
        &[
            Target::ChoosePicture,
            Target::RemovePicture,
            Target::SavePicture,
            Target::DiscardPicture,
        ],
        group,
    );

    col.heading(loc::text("Full name"));
    let name_field = Rect::new(x, col.y, width.min(metric(420)), field_height(&app.text));
    col.push(
        name_field,
        Kind::Field {
            target: Target::Name,
            hint: loc::text("Your full name"),
        },
    );
    col.y = name_field.bottom() + gap;
    col.buttons(&[Target::SaveName, Target::DiscardName], gap);
    let name_error = state.name_error().map(|reason| {
        let top = col.y;
        col.paragraph(loc::text(reason), Ink::Error, 0);
        let area = Rect::new(x, top, width, col.y - top);
        col.y += gap;
        area
    });
    let shown_to = match state.username() {
        Some(login) => loc::format(
            "Shown on the lock screen, in the Start menu and to other programs. Your login name stays {login}.",
            &[("login", login)],
        ),
        None => loc::text("Shown on the lock screen, in the Start menu and to other programs. Your login name stays unchanged.").to_owned(),
    };
    col.paragraph(&shown_to, Ink::Muted, group);

    col.heading(loc::text("Password"));
    col.paragraph(loc::text(PASSWORD_EXPLAINED), Ink::Muted, gap);
    col.paragraph(loc::text(KEYRINGS_EXPLAINED), Ink::Muted, gap);
    if let Some((result, failed)) = app.password_result() {
        col.paragraph(&result, if failed { Ink::Error } else { Ink::Body }, gap);
    }
    col.buttons(&[Target::ChangePassword], group);

    if let Some((status, failed)) = app.status() {
        col.paragraph(&status, if failed { Ink::Error } else { Ink::Muted }, gap);
    }
    if app.status_action().is_some() {
        col.buttons(&[Target::Status], gap);
    }

    Layout {
        scroll: 0,
        content_height: col.y + margin(),
        scrollbar_track: Rect::new(app.width - metric(12), 0, metric(12), app.height),
        elements: col.elements,
        name_error,
        dialog: None,
    }
}

pub fn content_height(app: &App) -> i32 {
    build(app).content_height
}

fn build_dialog(app: &App) -> Option<DialogLayout> {
    let view = &app.state().password.as_ref()?.view;
    let message = if view.messages.is_empty() {
        loc::text(DIALOG_EXPLAINED).to_owned()
    } else {
        view.messages.join("\n")
    };
    let complaint = app
        .complaint
        .as_ref()
        .map(shown)
        .or_else(|| match &view.outcome {
            Some(Outcome::Failed(error)) => Some(loc::text(error.message()).to_owned()),
            _ => None,
        });
    let note = match (&view.outcome, app.question()) {
        (Some(Outcome::Changed), _) => Some(loc::text(PASSWORD_CHANGED)),
        (None, None) => Some(loc::text("Waiting for the password program…")),
        _ => None,
    };
    let finished = view.outcome.is_some();
    let targets: &'static [Target] = if finished {
        &[Target::Cancel]
    } else {
        &[Target::Continue, Target::Cancel]
    };
    let buttons: Vec<_> = targets
        .iter()
        .map(|&target| {
            Button::new(
                label(app, target),
                if finished {
                    Look::Primary
                } else {
                    look(target)
                },
            )
            .enabled(app.enabled(target))
        })
        .collect();
    let focused = app
        .focus
        .and_then(|focus| targets.iter().position(|&target| target == focus));
    let window = Rect::new(0, 0, app.width, app.height);
    let style = DialogStyle::standard();
    let line = app.text.line_height(body_size());
    let below_prompt = metric(6) + field_height(&app.text);
    let spec = |content| {
        spec_for(
            &message,
            complaint.as_deref(),
            note,
            &buttons,
            focused,
            content,
        )
    };
    // A system's password program words its questions as it likes, over as many lines as it likes.
    let mut rows = app.prompt_text().map_or_else(Vec::new, |prompt| {
        let width = dialog::content_width(window, spec(Content::NONE).width, &style);
        text::wrap(&app.text, prompt, width.max(1), body_size())
    });
    let wanted = i32::try_from(rows.len().max(1)).unwrap_or(i32::MAX / 1024);
    let content = Content::exactly(wanted.saturating_mul(line) + below_prompt);
    let placed = dialog::layout(window, &app.text, &spec(content), &style);
    let band = placed.content;
    let (above, _) = band.split_bottom(below_prompt.min(band.height));
    // The end of a question too long even for the whole window is what it asks for.
    let room = usize::try_from(above.height / line.max(1))
        .unwrap_or(0)
        .max(1);
    rows.drain(..rows.len().saturating_sub(room));
    let prompt = Rect::new(
        band.x,
        band.y,
        band.width,
        i32::try_from(rows.len().max(1)).unwrap_or(1) * line,
    );
    let prompt_lines = rows
        .into_iter()
        .zip(0..)
        .map(|(row, index)| {
            (
                Rect::new(prompt.x, prompt.y + index * line, prompt.width, line),
                row,
            )
        })
        .collect();
    let field = Rect::new(
        band.x,
        prompt.bottom() + metric(6),
        band.width,
        field_height(&app.text),
    );
    Some(DialogLayout {
        message,
        complaint,
        note,
        targets,
        buttons,
        focused,
        content,
        placed,
        prompt,
        prompt_lines,
        field,
    })
}

pub fn layout(app: &App) -> Layout {
    let mut layout = build(app);
    let scroll = i32::try_from(app.scroll.within(layout.extent(app.height))).unwrap_or(0);
    layout.scroll = scroll;
    for el in &mut layout.elements {
        el.area = el.area.offset(0, -scroll);
    }
    layout.name_error = layout.name_error.map(|area| area.offset(0, -scroll));
    layout.dialog = build_dialog(app);
    layout
}

#[cfg(test)]
pub fn prompt_rows(app: &App) -> Vec<(Rect, String)> {
    layout(app)
        .dialog
        .map(|dialog| dialog.prompt_lines)
        .unwrap_or_default()
}

pub fn frame(canvas: &mut Canvas, app: &App) {
    let layout = layout(app);
    canvas.fill(
        Rect::new(0, 0, app.width, app.height),
        crate::theme::role_background(),
    );
    let field_style = field_style();
    for el in &layout.elements {
        match &el.kind {
            Kind::Text { text, size, ink } => {
                app.text
                    .draw_in(canvas, el.area, Align::Left, text, *size, ink.colour());
            }
            Kind::Picture => draw_picture(canvas, app, el.area),
            Kind::Field { target, hint } => {
                draw_field(canvas, app, el.area, *target, hint, &field_style);
            }
            Kind::Button(target) => {
                let style = crate::theme::button(look(*target), body_size())
                    .focused(app.focus == Some(*target));
                controls::button(
                    canvas,
                    &app.text,
                    el.area,
                    label(app, *target),
                    &style,
                    app.button_state(*target),
                );
            }
        }
    }
    app.scroll
        .bar(layout.scrollbar_track, layout.extent(app.height))
        .paint(canvas, scrollbar::Look::standard());
    if let Some(dialog) = &layout.dialog {
        dialog::paint(
            canvas,
            &app.text,
            &dialog.placed,
            &dialog.spec(),
            &DialogStyle::standard(),
            |index| {
                dialog
                    .targets
                    .get(index)
                    .map_or(seeddesk_ui::ButtonState::Disabled, |t| app.button_state(*t))
            },
        );
        for (area, words) in &dialog.prompt_lines {
            app.text.draw_in(
                canvas,
                *area,
                Align::Left,
                words,
                body_size(),
                crate::theme::role_text(),
            );
        }
        draw_field(
            canvas,
            app,
            dialog.field,
            Target::Response,
            "",
            &field_style,
        );
    }
}

fn draw_field(
    canvas: &mut Canvas,
    app: &App,
    area: Rect,
    target: Target,
    hint: &str,
    style: &FieldStyle,
) {
    let Some(field) = app.field(target) else {
        return;
    };
    let content = field_content_area(area);
    if app.enabled(target) {
        controls::styled_field_box(
            canvas,
            &app.text,
            area,
            content,
            field,
            app.focus == Some(target),
            hint,
            style,
        );
    } else {
        controls::disabled_field_box(canvas, &app.text, area, content, field, hint);
    }
}

fn draw_picture(canvas: &mut Canvas, app: &App, area: Rect) {
    if let Some(picture) = app.shown_picture() {
        canvas.picture(area, &picture);
        return;
    }
    canvas.fill(area, crate::theme::role_surface());
    let initial: String = app
        .display_name()
        .chars()
        .next()
        .map(|first| first.to_uppercase().collect())
        .unwrap_or_default();
    let height = app.text.line_height(heading_size());
    app.text.draw_in(
        canvas,
        Rect::new(area.x, area.centre_y() - height / 2, area.width, height),
        Align::Centre,
        &initial,
        heading_size(),
        crate::theme::role_text_muted(),
    );
}

pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let page = Rect::new(0, 0, app.width, app.height);
    if !x.is_finite() || !y.is_finite() || !page.holds(x, y) {
        return None;
    }
    payload_in(app, &layout(app), page, x, y)
}

fn payload_in(
    app: &App,
    layout: &Layout,
    page: Rect,
    x: f64,
    y: f64,
) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() || !page.holds(x, y) {
        return None;
    }
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect(loc::text(PAGE_LABEL), "page", false, page, &SOURCES);
    if let Some(dialog) = &layout.dialog {
        if !dialog::inspect(
            &mut hierarchy,
            &dialog.placed,
            &dialog.spec(),
            x,
            y,
            &SOURCES,
            &BUTTON_SOURCES,
        ) {
            if dialog.field.holds(x, y) {
                hierarchy.push_rect(
                    label(app, Target::Response),
                    "text-field",
                    app.enabled(Target::Response),
                    dialog.field,
                    &SOURCES,
                );
            } else if let Some(prompt) = app.prompt_text().filter(|_| dialog.prompt.holds(x, y)) {
                hierarchy.push_rect(prompt, "label", false, dialog.prompt, &SOURCES);
            }
        }
        return hierarchy.finish(x, y);
    }
    if let Some(el) = layout.elements.iter().find(|el| el.area.holds(x, y)) {
        let (text, role, interactive, sources) = el.describe(app);
        hierarchy.push_rect(text, role, interactive, el.area, sources);
    }
    hierarchy.finish(x, y)
}

fn scope(app: &App) -> WidgetValue {
    let state = app.state();
    let modal = state.password.as_ref().map(|_| ModalState {
        identity: DIALOG_ID.to_owned(),
        title: loc::text(DIALOG_TITLE).to_owned(),
    });
    let work = state.work.map(|work| WorkSnapshot {
        identity: work.id.to_string(),
        state: match work.status {
            WorkStatus::Pending => WorkState::Pending,
            WorkStatus::NeedsInput => WorkState::NeedsInput,
            WorkStatus::Succeeded => WorkState::Succeeded,
            WorkStatus::Failed => WorkState::Failed,
        },
    });
    WidgetValue::scope(modal, work)
}

fn question_resource(app: &App) -> Option<WidgetValue> {
    let dialog = app.state().password.as_ref()?;
    let prompt = dialog
        .view
        .prompt
        .as_ref()
        .filter(|_| dialog.view.outcome.is_none())?;
    Some(WidgetValue::resource(
        PROMPT_NAMESPACE,
        &prompt.id.to_string(),
        &dialog.id.to_string(),
    ))
}

fn control_state(app: &App, target: Target) -> WidgetInteractionState {
    let enabled = app.enabled(target);
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: enabled,
        focused: Some(app.focus == Some(target)),
        ..Default::default()
    }
}

pub fn inventory(app: &App, max_nodes: u32) -> WidgetInventoryPayload {
    let page = Rect::new(0, 0, app.width, app.height);
    let layout = layout(app);
    let mut nodes: Vec<WidgetInventoryNode> = Vec::new();
    let passive = WidgetInteractionState::default();
    if let Some(root) =
        payload_in(app, &layout, page, 1.0, 1.0).and_then(|answer| answer.nodes.into_iter().next())
    {
        nodes.push(WidgetInventoryNode {
            control_id: Some(PAGE_ID.to_owned()),
            value: Some(scope(app)),
            parent: None,
            label: root.label,
            role: root.role,
            interaction: passive,
            sources: root.sources,
            region: root.region,
        });
    }
    let root = (!nodes.is_empty()).then_some(0);
    let mut add = |point: (f64, f64),
                   parent: Option<usize>,
                   control_id: Option<&str>,
                   value: Option<WidgetValue>,
                   interaction: WidgetInteractionState|
     -> Option<usize> {
        let node = payload_in(app, &layout, page, point.0, point.1)?
            .nodes
            .pop()?;
        if nodes
            .iter()
            .any(|known| known.region == node.region && known.label == node.label)
        {
            return None;
        }
        nodes.push(WidgetInventoryNode {
            control_id: control_id.map(str::to_owned),
            value,
            parent,
            label: node.label,
            role: node.role,
            interaction,
            sources: node.sources,
            region: node.region,
        });
        Some(nodes.len() - 1)
    };
    if let Some(dialog) = &layout.dialog {
        let panel = (
            f64::from(dialog.placed.panel.x) + 1.0,
            f64::from(dialog.placed.panel.y) + 1.0,
        );
        let parent = add(panel, root, Some(DIALOG_ID), None, passive).or(root);
        for (area, _) in dialog
            .placed
            .lines
            .iter()
            .chain(&dialog.placed.note_lines)
            .chain(&dialog.placed.complaint_lines)
        {
            add(area.middle(), parent, None, None, passive);
        }
        if let Some(prompt) = app.prompt_text() {
            add(
                dialog.prompt.middle(),
                parent,
                Some("account-password-prompt"),
                Some(WidgetValue::text(prompt, None)),
                passive,
            );
        }
        // A secret box publishes no text, not even its length.
        add(
            dialog.field.middle(),
            parent,
            Some(Target::Response.control_id()),
            None,
            control_state(app, Target::Response),
        );
        for (target, area) in dialog.button_rects() {
            let value = (target == Target::Continue)
                .then(|| question_resource(app))
                .flatten();
            add(
                area.middle(),
                parent,
                Some(target.control_id()),
                value,
                control_state(app, target),
            );
        }
    } else {
        let current_status = app.status().map(|(status, _)| status);
        for el in &layout.elements {
            let (id, value, state) = match &el.kind {
                Kind::Text { .. } if layout.name_error.is_some_and(|area| area.y == el.area.y) => {
                    (Some("account-name-error"), None, passive)
                }
                Kind::Text { text, .. } => (
                    (current_status.as_deref() == Some(text.as_str())).then_some("account-status"),
                    None,
                    passive,
                ),
                Kind::Picture => (Some("account-photo"), None, passive),
                Kind::Field { target, .. } => (
                    Some(target.control_id()),
                    (*target == Target::Name)
                        .then(|| app.name.inventory_value())
                        .flatten(),
                    control_state(app, *target),
                ),
                Kind::Button(target) => {
                    (Some(target.control_id()), None, control_state(app, *target))
                }
            };
            add(el.area.middle(), root, id, value, state);
        }
    }
    let total = nodes.len();
    nodes.truncate((max_nodes as usize).min(MAX_INVENTORY_NODES));
    WidgetInventoryPayload {
        build_id: build_id(),
        nodes_total: Some(total),
        nodes_complete: total == nodes.len(),
        nodes,
    }
}
