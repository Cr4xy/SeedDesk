//! The standard controls every app's window draws the same way: a button, a
//! text field with its box, its hint, its selection and its caret, and a box
//! that is ticked or not.
//! The file browser draws its own with these, and so does every app around
//! it, so a button, a field or a checkbox looks and answers alike wherever it
//! appears.

use seeddesk_app_ui::ButtonPalette;
use seeddesk_ui::{hover_tint_argb, ButtonState};

use seeddesk_ui::appearance::skin::{self, State};

use crate::canvas::Canvas;
use crate::field::Field;
use crate::geom::Rect;
use crate::looks;
use crate::text::{Align, Ink, Text};
use crate::theme;
use crate::widget::WidgetSource;
use crate::widget_source;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Plain,
    Primary,
    Danger,
}

/// Custom button looks belong here rather than being painted ad hoc so hover tint, press, and
/// disabled behaviour stay shared. Use [`crate::tabs`] for tab strips.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonStyle {
    /// The face at rest, held down, and switched off. A face under the
    /// pointer is the resting one with the desktop's hover tint.
    pub palette: ButtonPalette,
    pub edge: ButtonEdge,
    pub label: u32,
    pub label_disabled: u32,
    pub label_size: f32,
    /// How far the label stands in from the button's left and right edges
    /// before it is shortened to fit.
    pub label_inset: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonEdge {
    Outlined {
        radius: i32,
        width: i32,
        colour: u32,
    },
    /// Square bevelled face (top/left light, bottom/right shadow); flips light/shadow when pressed
    /// and shifts the label down-right.
    Bevelled {
        thickness: i32,
        light: u32,
        shadow: u32,
    },
    Flat {
        radius: i32,
    },
}

// High contrast brings most outlines close to the same ink. Some regular
// palettes do too. Give the focus indicator a change in shape in either
// case, inside the control's existing bounds.
pub(crate) fn emphasize_focus(rest: u32, focus: u32) -> bool {
    use seeddesk_ui::appearance::{contrast_ratio, high_contrast, theme};
    let rgb = |ink| looks::colour(ink).rgb_channels();
    theme::with(|t| t.name != theme::ORIGINAL_NAME)
        && (high_contrast() || contrast_ratio(rgb(rest), rgb(focus)) < 3.0)
}

pub(crate) fn focus_width(width: i32, rest: u32, focus: u32) -> i32 {
    if width == 1 && emphasize_focus(rest, focus) {
        2
    } else {
        width
    }
}

impl ButtonStyle {
    #[must_use]
    pub fn standard(look: Look) -> Self {
        let palette = match look {
            Look::Primary => ButtonPalette::new(
                theme::button_primary(),
                theme::button_primary_pressed(),
                theme::role_button_disabled(),
            ),
            Look::Danger => ButtonPalette::new(
                theme::role_button_danger(),
                theme::role_button_danger_pressed(),
                theme::role_button_disabled(),
            ),
            Look::Plain => ButtonPalette::standard(),
        };
        Self {
            palette,
            edge: ButtonEdge::Outlined {
                radius: theme::role_radius(),
                width: 1,
                colour: theme::role_button_edge(),
            },
            label: theme::role_text_strong(),
            label_disabled: theme::role_text_muted(),
            label_size: theme::text_size(),
            label_inset: 0,
        }
    }

    /// Square button on [`theme::bevel`]; uses a darker face while held down because the flipped
    /// bevel already shows the press.
    #[must_use]
    pub fn bevelled(look: Look) -> Self {
        let standard = Self::standard(look);
        let bevel = theme::bevel();
        Self {
            palette: match look {
                Look::Plain => ButtonPalette::new(
                    theme::role_button_idle(),
                    theme::button_pushed(),
                    theme::role_button_disabled(),
                ),
                Look::Primary | Look::Danger => standard.palette,
            },
            edge: ButtonEdge::Bevelled {
                thickness: bevel.thickness,
                light: bevel.light,
                shadow: bevel.shadow,
            },
            label_disabled: theme::role_text_disabled(),
            ..standard
        }
    }

    /// Applies the focus border colour like a text field; intentional no-op unless the edge is
    /// [`ButtonEdge::Outlined`].
    #[must_use]
    pub fn focused(mut self, focused: bool) -> Self {
        if let (true, ButtonEdge::Outlined { colour, width, .. }) = (focused, &mut self.edge) {
            let focus = theme::field_edge_focused();
            *width = focus_width(*width, *colour, focus);
            *colour = focus;
        }
        self
    }

    #[must_use]
    pub fn choice(chosen: bool) -> Self {
        Self::standard(if chosen { Look::Primary } else { Look::Plain })
    }

    /// Label and icon-mark ink colour for `state`; custom marks must use this so they dim
    /// identically to text when disabled.
    #[must_use]
    pub fn ink(&self, state: ButtonState) -> u32 {
        if state == ButtonState::Disabled {
            self.label_disabled
        } else {
            self.label
        }
    }

    #[must_use]
    pub fn look(&self) -> skin::Look {
        let face = |state| looks::colour(self.palette.face(state));
        let faces = looks::widget()
            .rest(face(ButtonState::Idle))
            .hover(face(ButtonState::Hovered))
            .pressed(face(ButtonState::Pressed))
            .disabled(face(ButtonState::Disabled));
        match self.edge {
            ButtonEdge::Outlined {
                radius,
                width,
                colour,
            } => faces
                .edge(width, looks::colour(colour))
                .corners(looks::rounded(radius)),
            ButtonEdge::Bevelled {
                thickness,
                light,
                shadow,
            } => looks::bevelled(
                faces,
                Bevel {
                    thickness,
                    light,
                    shadow,
                },
            ),
            ButtonEdge::Flat { radius } => faces.corners(looks::rounded(radius)),
        }
    }

    /// Multiplies all style measurements by `scale` (buffer pixels per logical pixel) for windows
    /// laying out in buffer coordinates.
    #[must_use]
    pub fn scaled(self, scale: i32) -> Self {
        let scale = scale.max(1);
        Self {
            edge: match self.edge {
                ButtonEdge::Outlined {
                    radius,
                    width,
                    colour,
                } => ButtonEdge::Outlined {
                    radius: radius * scale,
                    width: width * scale,
                    colour,
                },
                ButtonEdge::Bevelled {
                    thickness,
                    light,
                    shadow,
                } => ButtonEdge::Bevelled {
                    thickness: thickness * scale,
                    light,
                    shadow,
                },
                ButtonEdge::Flat { radius } => ButtonEdge::Flat {
                    radius: radius * scale,
                },
            },
            label_size: self.label_size * scale as f32,
            label_inset: self.label_inset * scale,
            ..self
        }
    }
}

pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);

pub fn button(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    label: &str,
    style: &ButtonStyle,
    state: ButtonState,
) {
    button_faded(canvas, text, area, label, style, state, 1.0);
}

/// Draws [`button`] blended at `strength` across face, edge, and label for fading nodes;
/// pixel-identical to [`button`] at full strength.
pub fn button_faded(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    label: &str,
    style: &ButtonStyle,
    state: ButtonState,
    strength: f64,
) {
    let _control = canvas.control_area(area);
    if area.is_empty() || strength <= 0.0 {
        return;
    }
    let label_area = button_face(canvas, area, style, state, strength);
    text.draw_in_ink(
        canvas,
        label_area.inset_xy(style.label_inset, 0),
        Align::Centre,
        label,
        style.label_size,
        Ink::faded(style.ink(state), strength),
    );
}

/// Draws a button with a custom `mark` callback receiving the inset label box and state-dimmed ink;
/// draws nothing and skips `mark` when `area` has no room.
pub fn marked_button(
    canvas: &mut Canvas,
    area: Rect,
    style: &ButtonStyle,
    state: ButtonState,
    mark: impl FnOnce(&mut Canvas, Rect, u32),
) {
    let _control = canvas.control_area(area);
    if area.is_empty() {
        return;
    }
    let mark_area = button_face(canvas, area, style, state, 1.0);
    mark(
        canvas,
        mark_area.inset_xy(style.label_inset, 0),
        style.ink(state),
    );
}

/// Icon button that draws only its muted mark at rest and reveals `style`'s face (usually
/// [`ButtonEdge::Flat`]) only while hovered or held; passes `mark` the inset box and ink.
pub fn quiet_button(
    canvas: &mut Canvas,
    area: Rect,
    style: &ButtonStyle,
    state: ButtonState,
    mark: impl FnOnce(&mut Canvas, Rect, u32),
) {
    let _control = canvas.control_area(area);
    if area.is_empty() {
        return;
    }
    let inside = area.inset_xy(style.label_inset, 0);
    match state {
        ButtonState::Hovered | ButtonState::Pressed => {
            marked_button(canvas, area, style, state, mark);
        }
        ButtonState::Idle => mark(canvas, inside, theme::role_text_muted()),
        ButtonState::Disabled => mark(canvas, inside, style.label_disabled),
    }
}

/// Layout for left-aligned, top-anchored wrapped button labels (e.g., settings rows) sharing
/// standard button faces and states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrappedLabel {
    pub top: i32,
    pub line_height: i32,
    /// Extra left space reserved inside `style.label_inset` for a caller-drawn leading mark (e.g.,
    /// option ring); 0 for text-only.
    pub lead: i32,
}

impl WrappedLabel {
    #[must_use]
    pub fn area(self, area: Rect, style: &ButtonStyle) -> Rect {
        let left = area.x + style.label_inset + self.lead;
        let top = area.y + self.top;
        Rect::new(
            left,
            top,
            (area.right() - style.label_inset - left).max(0),
            (area.bottom() - top).max(0),
        )
    }

    /// Returns the exact wrapped lines [`wrapped_button`] draws for `width` so callers can size the
    /// button's height.
    #[must_use]
    pub fn lines(self, text: &Text, label: &str, width: i32, style: &ButtonStyle) -> Vec<String> {
        let words = self.area(Rect::new(0, 0, width, 0), style).width;
        crate::text::wrap(text, label, words, style.label_size)
    }
}

/// Draws a button with left-aligned `label` wrapped per `layout`; lines that would start below
/// `area` are skipped.
pub fn wrapped_button(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    label: &str,
    style: &ButtonStyle,
    state: ButtonState,
    layout: WrappedLabel,
) {
    let _control = canvas.control_area(area);
    if area.is_empty() {
        return;
    }
    let face = button_face(canvas, area, style, state, 1.0);
    let words = layout.area(face, style);
    let ink = style.ink(state);
    for (index, line) in layout
        .lines(text, label, area.width, style)
        .iter()
        .enumerate()
    {
        let y = words.y
            + i32::try_from(index)
                .unwrap_or(i32::MAX)
                .saturating_mul(layout.line_height);
        if y >= face.bottom() {
            break;
        }
        text.draw_in(
            canvas,
            Rect::new(words.x, y, words.width, layout.line_height),
            Align::Left,
            line,
            style.label_size,
            ink,
        );
    }
}

fn button_face(
    canvas: &mut Canvas,
    area: Rect,
    style: &ButtonStyle,
    state: ButtonState,
    strength: f64,
) -> Rect {
    let look = style.look();
    let focused = state != ButtonState::Disabled
        && matches!(style.edge, ButtonEdge::Outlined { colour, .. } if looks::shows_focus(colour));
    let state = looks::state(state).focused(focused);
    looks::paint(canvas, strength, |canvas, theme| {
        skin::button(canvas, theme, looks::area(area), &look, state);
        // A pushed bevelled button carries its label down with its face.
        looks::rect(skin::button_inside(theme, looks::area(area), &look, state))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckBoxStyle {
    pub face: u32,
    pub edge: u32,
    pub hovered_edge: u32,
    /// Ticked check box colours; under the pointer `ticked_face` takes the shared button hover
    /// tint.
    pub ticked_face: u32,
    pub ticked_edge: u32,
    pub tick: u32,
    pub disabled_face: u32,
    pub label: u32,
    pub disabled_label: u32,
}

impl CheckBoxStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            face: theme::role_field(),
            edge: theme::role_field_edge(),
            hovered_edge: hover_tint_argb(theme::role_field_edge()),
            ticked_face: theme::button_primary(),
            ticked_edge: theme::role_button_edge(),
            tick: theme::role_text_strong(),
            disabled_face: theme::role_button_disabled(),
            label: theme::role_text(),
            disabled_label: theme::role_text_muted(),
        }
    }

    /// Applies the focus border colour regardless of ticked or hovered state.
    #[must_use]
    pub fn focused(mut self, focused: bool) -> Self {
        if focused {
            let edge = theme::field_edge_focused();
            self.edge = edge;
            self.hovered_edge = edge;
            self.ticked_edge = edge;
        }
        self
    }
}

#[must_use]
pub fn check_box_side(height: i32) -> i32 {
    height.min(theme::text_size() as i32 + 6).max(8)
}

#[must_use]
pub fn check_box_width(text: &Text, label: &str, height: i32) -> i32 {
    check_box_side(height) + theme::role_gap() + text.measure(label, theme::text_size())
}

pub fn check_box(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    label: &str,
    on: bool,
    enabled: bool,
) {
    styled_check_box(
        canvas,
        text,
        area,
        label,
        on,
        if enabled {
            ButtonState::Idle
        } else {
            ButtonState::Disabled
        },
        &CheckBoxStyle::standard(),
    );
}

pub fn styled_check_box(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    label: &str,
    on: bool,
    state: ButtonState,
    style: &CheckBoxStyle,
) {
    let _control = canvas.control_area(area);
    if area.is_empty() {
        return;
    }
    let side = check_box_side(area.height);
    let square = Rect::new(area.x, area.centre_y() - side / 2, side, side);
    check_box_square(canvas, square, on, state, style);
    let words = Rect::new(
        square.right() + theme::role_gap(),
        area.y,
        (area.right() - square.right() - theme::role_gap()).max(0),
        area.height,
    );
    text.draw_in(
        canvas,
        words,
        Align::Left,
        label,
        theme::text_size(),
        if state == ButtonState::Disabled {
            style.disabled_label
        } else {
            style.label
        },
    );
}

/// Caps corner radius at 1/4 of the box side so heavily rounded themes cannot turn a check box into
/// a circle.
#[must_use]
pub fn check_box_radius(square: Rect) -> i32 {
    theme::role_radius().min(square.width.min(square.height) / 4)
}

pub fn check_box_square(
    canvas: &mut Canvas,
    square: Rect,
    on: bool,
    state: ButtonState,
    style: &CheckBoxStyle,
) {
    if square.is_empty() {
        return;
    }
    let lit = matches!(state, ButtonState::Hovered | ButtonState::Pressed);
    let (edge, face) = match (state, on) {
        (ButtonState::Disabled, _) => (style.edge, style.disabled_face),
        (_, true) if lit => (style.ticked_edge, hover_tint_argb(style.ticked_face)),
        (_, true) => (style.ticked_edge, style.ticked_face),
        (_, false) if lit => (style.hovered_edge, style.face),
        (_, false) => (style.edge, style.face),
    };
    // Only focused() sets all three edges to the focus colour; hover or tick alone must not widen
    // the outline.
    let wide = state != ButtonState::Disabled
        && style.edge == style.hovered_edge
        && style.edge == style.ticked_edge
        && style.edge == theme::field_edge_focused()
        && emphasize_focus(
            if on {
                theme::role_button_edge()
            } else {
                theme::role_field_edge()
            },
            style.edge,
        );
    let look = looks::widget()
        .rest(looks::colour(face))
        .edge(if wide { 2 } else { 1 }, looks::colour(edge))
        .corners(looks::rounded(check_box_radius(square)))
        .mark(looks::colour(style.tick));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::check_box(
            canvas,
            theme,
            looks::area(square),
            &look,
            looks::state(state)
                .selected(on)
                .focused(state != ButtonState::Disabled && looks::shows_focus(edge)),
        );
    });
}
/// Byte index in the field's text at surface-local `x`; password bullets map back to source
/// character boundaries.
pub fn field_index_at(text: &Text, state: &Field, area: Rect, x: i32) -> usize {
    crate::field_input::View {
        field: state,
        text,
        area,
        size: theme::text_size(),
    }
    .index_at(f64::from(x))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldStyle {
    pub face: u32,
    pub edge: u32,
    pub hovered_edge: u32,
    pub focused_edge: u32,
    pub radius: i32,
    pub ink: u32,
    pub selection: u32,
    pub caret: u32,
    pub hint: u32,
    pub size: f32,
    pub edge_width: i32,
    /// Replaces the rounded outline with a sunken bevel (`None` for standard). Rest `edge` is
    /// omitted; `focused_edge` draws when focused, and `hovered_edge` draws only when it differs
    /// from `edge`.
    pub sunken: Option<Bevel>,
    /// Keeps the hint visible under the caret while focused and empty (e.g., showing a previous
    /// value until typing starts).
    pub hint_with_keys: bool,
}

pub use seeddesk_app_drawing::bevel::Bevel;

impl FieldStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            face: theme::role_field(),
            edge: theme::role_field_edge(),
            hovered_edge: theme::role_field_edge(),
            focused_edge: theme::field_edge_focused(),
            radius: theme::role_radius(),
            ink: theme::role_text(),
            selection: theme::field_selection(),
            caret: theme::role_caret(),
            hint: theme::role_text_muted(),
            size: theme::text_size(),
            edge_width: 1,
            sunken: None,
            hint_with_keys: false,
        }
    }

    /// Multiplies all style measurements by `scale` (buffer pixels per logical pixel) for windows
    /// laying out in buffer coordinates.
    #[must_use]
    pub fn scaled(self, scale: i32) -> Self {
        let scale = scale.max(1);
        Self {
            size: self.size * scale as f32,
            radius: self.radius * scale,
            edge_width: self.edge_width * scale,
            sunken: self.sunken.map(|bevel| Bevel {
                thickness: bevel.thickness * scale,
                ..bevel
            }),
            ..self
        }
    }
}

impl FieldStyle {
    #[must_use]
    pub fn look(&self, focused: bool, hovered: bool) -> skin::Look {
        let face = looks::widget().rest(looks::colour(self.face));
        if let Some(bevel) = self.sunken {
            let line = if focused {
                Some(self.focused_edge)
            } else if hovered && self.hovered_edge != self.edge {
                Some(self.hovered_edge)
            } else {
                None
            };
            let look = looks::bevelled(face, bevel);
            return match line {
                Some(colour) => look.edge(1, looks::colour(colour)),
                None => look,
            };
        }
        let edge = if focused {
            self.focused_edge
        } else if hovered {
            self.hovered_edge
        } else {
            self.edge
        };
        // Keep width unchanged when all edges share an error colour (focused_edge == edge).
        let width = if focused && self.focused_edge != self.edge {
            focus_width(self.edge_width, self.edge, self.focused_edge)
        } else {
            self.edge_width
        };
        face.edge(width, looks::colour(edge))
            .corners(looks::rounded(self.radius))
    }

    #[must_use]
    pub fn view<'a>(
        self,
        text: &'a Text,
        state: &'a Field,
        content: Rect,
    ) -> crate::field_input::View<'a> {
        crate::field_input::View {
            field: state,
            text,
            area: content,
            size: self.size,
        }
    }

    /// Byte index in `content` at surface-local `x` (measured at `self.size`); password bullets map
    /// back to source character boundaries.
    #[must_use]
    pub fn index_at(self, text: &Text, state: &Field, content: Rect, x: i32) -> usize {
        self.view(text, state, content).index_at(f64::from(x))
    }

    /// Paints only the field's text, selection, and caret in this style, for fields using
    /// [`field_frame`] with custom disabled/background fills.
    pub fn paint_line(
        self,
        canvas: &mut Canvas,
        text: &Text,
        content: Rect,
        state: &Field,
        focused: bool,
    ) {
        crate::field_input::paint_line(
            canvas,
            text,
            state,
            content,
            self.size,
            focused,
            self.ink,
            self.selection,
            self.caret,
        );
    }
}

pub const FIELD_TEXT_INSET: i32 = 6;

/// Text content rect inside `area`; hit-testing ([`crate::field_input::View`]) must pass this same
/// rect so clicks land on the drawn glyphs.
pub const fn field_text_area(area: Rect) -> Rect {
    area.inset_xy(FIELD_TEXT_INSET, 0)
}

/// Draws a complete text field (`area` is the outer box; `content` is the inset text rect that
/// [`field_index_at`] must also use). Pass `""` for no hint.
pub fn field_box(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    content: Rect,
    state: &Field,
    focused: bool,
    hint: &str,
) {
    styled_field_box(
        canvas,
        text,
        area,
        content,
        state,
        focused,
        hint,
        &FieldStyle::standard(),
    );
}

/// [`field_box`] in a window's own style. A host's input
/// [`crate::field_input::View`] names `content` and `style.size`, so a press
/// lands on the letter this draws under the pointer.
#[allow(clippy::too_many_arguments)]
pub fn styled_field_box(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    content: Rect,
    state: &Field,
    focused: bool,
    hint: &str,
    style: &FieldStyle,
) {
    if area.is_empty() {
        return;
    }
    let (_trusted, size) = crate::field_input::field_metrics(state, style.size);
    let built_in;
    let style = if state.is_sensitive() {
        crate::field_input::protect_field(canvas, area);
        built_in = FieldStyle {
            size,
            ..FieldStyle::standard()
        };
        &built_in
    } else {
        style
    };
    field_frame(canvas, area, style, focused, false, 1.0);
    field_or_hint(canvas, text, content, state, focused, hint, style);
}

/// Draws a disabled text field (button-disabled face, never focused border, no caret); pass the
/// same `content` rect as [`field_box`] so text position stays identical.
pub fn disabled_field_box(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    content: Rect,
    state: &Field,
    hint: &str,
) {
    if area.is_empty() {
        return;
    }
    let _trusted = state.is_sensitive().then(|| {
        crate::field_input::protect_field(canvas, area);
        seeddesk_ui::appearance::TrustedSurface::enter()
    });
    let look = looks::widget()
        .rest(looks::colour(theme::role_button_disabled()))
        .edge(1, looks::colour(theme::role_field_edge()))
        .corners(looks::rounded(theme::role_radius()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::field(
            canvas,
            theme,
            looks::area(area),
            &look,
            State::REST.disabled(true),
        );
    });
    field_or_hint(
        canvas,
        text,
        content,
        state,
        false,
        hint,
        &FieldStyle::standard(),
    );
}

fn field_or_hint(
    canvas: &mut Canvas,
    text: &Text,
    content: Rect,
    state: &Field,
    focused: bool,
    hint: &str,
    style: &FieldStyle,
) {
    // A field selects its own text; its hint is no text of the window.
    let _unrecorded = crate::shown_text::unrecorded();
    let hinted = state.is_empty() && (!focused || style.hint_with_keys);
    if hinted {
        let hint_area = if state.is_multiline() {
            Rect::new(
                content.x,
                content.y,
                content.width,
                text.line_height(style.size).min(content.height),
            )
        } else {
            content
        };
        text.draw_in(canvas, hint_area, Align::Left, hint, style.size, style.hint);
    }
    if !hinted || focused {
        crate::field_input::paint_line(
            canvas,
            text,
            state,
            content,
            style.size,
            focused,
            style.ink,
            style.selection,
            style.caret,
        );
    }
}

/// Draws only the field box and edge blended at `strength`, for fields that render custom unfocused
/// content inside it and use [`crate::field_input::paint_line_inked`] when focused.
pub fn field_frame(
    canvas: &mut Canvas,
    area: Rect,
    style: &FieldStyle,
    focused: bool,
    hovered: bool,
    strength: f64,
) {
    let look = style.look(focused, hovered);
    looks::paint(canvas, strength, |canvas, theme| {
        skin::field(
            canvas,
            theme,
            looks::area(area),
            &look,
            State::REST.focused(focused).hovered(hovered),
        );
    });
}

pub fn disabled_field_frame(canvas: &mut Canvas, area: Rect, style: &FieldStyle) {
    let look = looks::widget()
        .rest(looks::colour(theme::role_button_disabled()))
        .edge(style.edge_width, looks::colour(style.edge))
        .corners(looks::rounded(style.radius));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::field(
            canvas,
            theme,
            looks::area(area),
            &look,
            State::REST.disabled(true),
        );
    });
}

pub fn field(canvas: &mut Canvas, text: &Text, area: Rect, state: &Field, focused: bool) {
    crate::field_input::paint_line(
        canvas,
        text,
        state,
        area,
        theme::text_size(),
        focused,
        theme::role_text(),
        theme::field_selection(),
        theme::role_caret(),
    );
}

#[cfg(test)]
mod tests {
    use super::{
        button, button_faded, check_box, check_box_side, check_box_square, check_box_width,
        field_frame, marked_button, quiet_button, styled_check_box, styled_field_box,
        wrapped_button, Bevel, ButtonEdge, ButtonStyle, CheckBoxStyle, FieldStyle, Look,
        WrappedLabel,
    };
    use crate::canvas::Canvas;
    use crate::field::Field;
    use crate::geom::Rect;
    use crate::test_harness::TestFrame;
    use crate::text::{Align, Text};
    use crate::theme;
    use seeddesk_app_ui::ButtonPalette;
    use seeddesk_ui::hover_tint_argb;
    use seeddesk_ui::ButtonState::{self, Disabled, Hovered, Idle, Pressed};

    const GROUND: u32 = 0xff00_0000;
    const LIGHT: u32 = 0xff80_8080;
    const SHADOW: u32 = 0xff10_1010;
    const SQUARE: Rect = Rect::new(10, 10, 20, 20);
    const AREA: Rect = Rect::new(4, 4, 40, 20);
    const SENTENCE: &str = "Use the clock the network keeps rather than the one this machine keeps";

    fn painted(draw: impl FnOnce(&mut Canvas, &Text)) -> TestFrame {
        TestFrame::paint_text(160, 48, Some(GROUND), draw)
    }
    fn paint_bytes(w: i32, h: i32, scale: i32, draw: impl FnOnce(&mut Canvas)) -> Vec<u8> {
        let mut bytes = vec![0_u8; (w * h * 4) as usize];
        let mut c = Canvas::new(&mut bytes, w, h, scale);
        c.clear(GROUND);
        draw(&mut c);
        bytes
    }
    fn px(bytes: &[u8], width: i32, x: i32, y: i32) -> u32 {
        let at = ((y * width + x) * 4) as usize;
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }
    fn odd_check() -> CheckBoxStyle {
        CheckBoxStyle {
            face: 0xff10_2030,
            edge: 0xff40_5060,
            hovered_edge: 0xff70_8090,
            ticked_face: 0xff20_6040,
            ticked_edge: 0xff30_a070,
            tick: 0xff01_0203,
            disabled_face: 0xff22_2222,
            label: 0xffee_ddcc,
            disabled_label: 0xff88_7766,
        }
    }
    fn bevelled() -> ButtonStyle {
        ButtonStyle {
            palette: ButtonPalette::new(0xff303030, 0xff202020, 0xff282828),
            edge: ButtonEdge::Bevelled {
                thickness: 1,
                light: LIGHT,
                shadow: SHADOW,
            },
            label: 0xffffffff,
            label_disabled: 0xff606060,
            label_size: theme::text_size(),
            label_inset: 4,
        }
    }
    fn drawn_btn(t: &Text, s: &ButtonStyle, st: ButtonState, pts: &[(i32, i32)]) -> Vec<u32> {
        let b = paint_bytes(48, 28, 1, |c| button(c, t, AREA, "", s, st));
        pts.iter().map(|&(x, y)| px(&b, 48, x, y)).collect()
    }

    /// A check box stays a box in every theme: a theme that rounds its
    /// buttons well off (Conversation Pit) must not round the small box
    /// into a ring, which is what a radio button looks like.
    #[test]
    fn a_check_box_is_square_cornered_in_every_theme() {
        let before = seeddesk_ui::appearance::current();
        let box_side = super::check_box_side(40);
        for snapshot in crate::own_colours::themes() {
            seeddesk_ui::appearance::adopt(snapshot);
            let radius = super::check_box_radius(Rect::new(0, 0, box_side, box_side));
            assert!(
                radius * 4 <= box_side,
                "{}: a {box_side}px box rounded by {radius}px reads as a ring",
                seeddesk_ui::appearance::theme::with(|theme| theme.name.clone())
            );
            assert_eq!(radius, theme::role_radius().min(box_side / 4));
        }
        seeddesk_ui::appearance::adopt(before);
    }

    #[test]
    fn check_box_styles_states_focus_and_width() {
        let s = odd_check();
        let sq_f =
            |on, st, cs: &CheckBoxStyle| painted(|c, _| check_box_square(c, SQUARE, on, st, cs));
        let face = |f: &TestFrame| f.pixel(SQUARE.x + 3, SQUARE.y + 3);
        let edge = |f: &TestFrame| f.pixel(SQUARE.centre_x(), SQUARE.y);

        for (on, st, ef, ee, tick) in [
            (false, Idle, s.face, s.edge, false),
            (false, Hovered, s.face, s.hovered_edge, false),
            (true, Idle, s.ticked_face, s.ticked_edge, true),
            (
                true,
                Pressed,
                hover_tint_argb(s.ticked_face),
                s.ticked_edge,
                true,
            ),
            (true, Disabled, s.disabled_face, s.edge, true),
        ] {
            let f = sq_f(on, st, &s);
            assert_eq!(
                (face(&f), edge(&f), f.holds(SQUARE, s.tick)),
                (ef, ee, tick),
                "{on}:{st:?}"
            );
        }

        let std_c = CheckBoxStyle::standard();
        assert_eq!(std_c.focused(false), std_c);
        let keyed = std_c.focused(true);
        for on in [false, true] {
            for st in [Idle, Hovered] {
                let f = sq_f(on, st, &keyed);
                assert_eq!(edge(&f), theme::field_edge_focused());
                assert_eq!(face(&f), face(&sq_f(on, st, &std_c)));
            }
        }

        let area = Rect::new(4, 8, 150, 30);
        let side = check_box_side(area.height);
        let sq = Rect::new(area.x, area.centre_y() - side / 2, side, side);
        let ticked = painted(|c, t| check_box(c, t, area, "Hidden", true, true));
        assert_eq!(ticked.pixel(sq.x + 3, sq.y + 3), theme::button_primary());
        assert_eq!(ticked.pixel(sq.centre_x(), sq.y), theme::role_button_edge());
        assert!(ticked.holds(sq, theme::role_text_strong()));
        let plain = painted(|c, t| check_box(c, t, area, "Hidden", false, true));
        assert_eq!(plain.pixel(sq.x + 3, sq.y + 3), theme::role_field());
        let off = painted(|c, t| check_box(c, t, area, "Hidden", true, false));
        assert_eq!(off.pixel(sq.x + 3, sq.y + 3), theme::role_button_disabled());
        assert_eq!(
            (std_c.label, std_c.disabled_label),
            (theme::role_text(), theme::role_text_muted())
        );

        let beside = Rect::new(area.x + side, area.y, area.width - side, area.height);
        for (st, col) in [(Idle, s.label), (Disabled, s.disabled_label)] {
            assert!(
                painted(|c, t| styled_check_box(c, t, area, "Shown", false, st, &s))
                    .holds(beside, col)
            );
        }
        let text = Text::new().expect("font");
        assert_eq!(
            check_box_width(&text, "Shown", area.height),
            side + theme::role_gap() + text.measure("Shown", theme::text_size()),
        );
    }

    #[test]
    fn button_edges_looks_labels_marks_quiet_choice_fading_and_scaling() {
        let text = Text::new().expect("font");
        let bev = bevelled();
        let fp = (AREA.centre_x(), AREA.bottom() - 3);
        let pts = [(AREA.x, AREA.y + 5), (AREA.right() - 1, AREA.y + 5), fp];
        assert_eq!(
            drawn_btn(&text, &bev, Idle, &pts),
            [LIGHT, SHADOW, 0xff303030]
        );
        assert_eq!(
            drawn_btn(&text, &bev, Pressed, &pts),
            [SHADOW, LIGHT, 0xff202020]
        );
        assert_eq!(
            drawn_btn(&text, &bev, Hovered, &[fp]),
            [hover_tint_argb(0xff303030)]
        );
        assert_eq!(
            drawn_btn(&text, &bev, Idle, &[(AREA.x - 1, AREA.y)]),
            [GROUND]
        );

        let bb = paint_bytes(48, 28, 1, |c| {
            let b = Bevel {
                thickness: 1,
                light: LIGHT,
                shadow: SHADOW,
            };
            b.raised(c, Rect::new(2, 2, 12, 12), 0xff202020);
            b.sunken(c, Rect::new(20, 2, 12, 12), 0xff303030);
        });
        let got: Vec<_> = [(6, 2), (6, 13), (6, 6), (24, 2), (31, 6), (24, 6), (17, 6)]
            .into_iter()
            .map(|(x, y)| px(&bb, 48, x, y))
            .collect();
        assert_eq!(
            got,
            [LIGHT, SHADOW, 0xff202020, SHADOW, LIGHT, 0xff303030, GROUND]
        );

        let corners = [(AREA.x, AREA.y), (AREA.right() - 1, AREA.bottom() - 1)];
        let square = ButtonStyle {
            edge: ButtonEdge::Flat { radius: 0 },
            ..bev
        };
        let rounded = ButtonStyle {
            edge: ButtonEdge::Flat { radius: 6 },
            ..bev
        };
        assert_eq!(
            drawn_btn(&text, &square, Idle, &corners),
            [0xff303030, 0xff303030]
        );
        assert_eq!(drawn_btn(&text, &rounded, Idle, &corners), [GROUND, GROUND]);

        let ink_px = |st: ButtonState| {
            let b = paint_bytes(48, 28, 1, |c| {
                button(c, &text, AREA, "WWWWWWWWWW", &square, st)
            });
            let b = &b;
            (AREA.y..AREA.bottom())
                .flat_map(|y| (AREA.x..AREA.right()).map(move |x| (x, px(b, 48, x, y))))
                .filter(|&(_, p)| p != square.palette.face(st))
                .collect::<Vec<_>>()
        };
        let enabled = ink_px(Idle);
        assert!(enabled.iter().any(|&(_, p)| p == 0xffffffff));
        assert!(enabled
            .iter()
            .all(|&(x, _)| x >= AREA.x + 4 && x < AREA.right() - 4));
        let disabled = ink_px(Disabled);
        assert!(
            disabled.iter().any(|&(_, p)| p == 0xff606060)
                && !disabled.iter().any(|&(_, p)| p == 0xffffffff)
        );

        for st in [Idle, Hovered, Pressed] {
            assert_eq!(bev.ink(st), bev.label);
        }
        assert_eq!(bev.ink(Disabled), bev.label_disabled);

        let edge_px = |s: ButtonStyle| drawn_btn(&text, &s, Idle, &[(AREA.x, AREA.centre_y())])[0];
        assert_eq!(
            edge_px(ButtonStyle::standard(Look::Plain).focused(true)),
            theme::field_edge_focused()
        );
        assert_eq!(
            edge_px(ButtonStyle::standard(Look::Plain).focused(false)),
            theme::role_button_edge()
        );
        assert_eq!(bev.focused(true), bev);

        let tb = theme::bevel();
        let tb_edge = ButtonEdge::Bevelled {
            thickness: tb.thickness,
            light: tb.light,
            shadow: tb.shadow,
        };
        for (look, idle, pressed) in [
            (
                Look::Plain,
                theme::role_button_idle(),
                theme::button_pressed(),
            ),
            (
                Look::Primary,
                theme::button_primary(),
                theme::button_primary_pressed(),
            ),
            (
                Look::Danger,
                theme::role_button_danger(),
                theme::role_button_danger_pressed(),
            ),
        ] {
            let ss = ButtonStyle::standard(look);
            for (st, face) in [
                (Idle, idle),
                (Hovered, hover_tint_argb(idle)),
                (Pressed, pressed),
                (Disabled, theme::role_button_disabled()),
            ] {
                let got = drawn_btn(&text, &ss, st, &[(AREA.x, AREA.centre_y()), fp]);
                assert_eq!(got, [theme::role_button_edge(), face], "{look:?} {st:?}");
            }
            let bs = ButtonStyle::bevelled(look);
            assert_eq!(
                (bs.edge, bs.palette.face(Idle)),
                (tb_edge, ss.palette.face(Idle))
            );
            assert_eq!(
                (bs.label, bs.label_disabled),
                (ss.label, theme::role_text_disabled())
            );
        }
        assert_eq!(
            ButtonStyle::bevelled(Look::Plain).palette.face(Pressed),
            theme::button_pushed()
        );
        assert_eq!(
            ButtonStyle::choice(true),
            ButtonStyle::standard(Look::Primary)
        );
        assert_eq!(
            ButtonStyle::choice(false),
            ButtonStyle::standard(Look::Plain)
        );
        assert_ne!(
            ButtonStyle::choice(true).palette.face(Idle),
            ButtonStyle::choice(false).palette.face(Idle)
        );
        for s in [Idle, Hovered, Pressed] {
            assert_eq!(ButtonStyle::choice(true).ink(s), theme::role_text_strong());
        }
        assert_eq!(
            ButtonStyle::choice(true).ink(Disabled),
            theme::role_text_muted()
        );

        let label_corner = |style: &ButtonStyle, st: ButtonState| {
            let b = paint_bytes(48, 28, 1, |c| button(c, &text, AREA, "Go", style, st));
            let (face, ins) = (style.palette.face(st), AREA.inset(2));
            let mut corner = (i32::MAX, i32::MAX);
            for y in ins.y..ins.bottom() {
                for x in ins.x..ins.right() {
                    if px(&b, 48, x, y) != face {
                        corner = (corner.0.min(x), corner.1.min(y));
                    }
                }
            }
            assert_ne!(corner, (i32::MAX, i32::MAX));
            corner
        };
        let (x, y) = label_corner(&bev, Hovered);
        assert_eq!(label_corner(&bev, Pressed), (x + 1, y + 1));
        assert_eq!(
            label_corner(&square, Pressed),
            label_corner(&square, Hovered)
        );

        for (st, ink) in [
            (Idle, bev.label),
            (Hovered, bev.label),
            (Pressed, bev.label),
            (Disabled, bev.label_disabled),
        ] {
            let mut asked = None;
            let b = paint_bytes(48, 28, 1, |c| {
                marked_button(c, AREA, &bev, st, |c, ins, col| {
                    asked = Some((ins, col));
                    c.fill(Rect::new(ins.centre_x(), ins.centre_y(), 1, 1), col);
                });
            });
            let carried = if st == Pressed {
                Rect::new(AREA.x + 1, AREA.y + 1, AREA.width, AREA.height)
            } else {
                AREA
            };
            let ins = carried.inset_xy(bev.label_inset, 0);
            assert_eq!(asked, Some((ins, ink)));
            assert_eq!(px(&b, 48, fp.0, fp.1), bev.palette.face(st));
            assert_eq!(px(&b, 48, ins.centre_x(), ins.centre_y()), ink);
        }
        let mut asked = false;
        let frame = TestFrame::paint(48, 28, Some(GROUND), |c| {
            marked_button(c, Rect::EMPTY, &bev, Idle, |_, _, _| asked = true);
        });
        assert!(!asked && frame.is_solid(GROUND));

        let plain_btn = ButtonStyle::standard(Look::Plain);
        for st in [Idle, Pressed, Disabled] {
            let a = paint_bytes(48, 28, 1, |c| button(c, &text, AREA, "Go", &plain_btn, st));
            let b = paint_bytes(48, 28, 1, |c| {
                marked_button(c, AREA, &plain_btn, st, |c, ins, ink| {
                    text.draw_in(c, ins, Align::Centre, "Go", plain_btn.label_size, ink);
                });
            });
            assert_eq!(a, b);
        }

        let qs = ButtonStyle {
            edge: ButtonEdge::Flat { radius: 2 },
            label: 0xffff_0000,
            ..plain_btn
        };
        for (st, bg, exp_ink) in [
            (Idle, GROUND, theme::role_text_muted()),
            (Hovered, qs.palette.face(Hovered), qs.label),
            (Pressed, qs.palette.face(Pressed), qs.label),
            (Disabled, GROUND, qs.label_disabled),
        ] {
            let mut inks = Vec::new();
            let b = paint_bytes(160, 48, 1, |c| {
                quiet_button(c, AREA, &qs, st, |c, ins, ink| {
                    inks.push(ink);
                    c.fill(ins.inset(8), ink);
                });
            });
            assert_eq!(
                (px(&b, 160, AREA.x + 4, AREA.y + 4), inks),
                (bg, vec![exp_ink]),
                "{st:?}"
            );
        }

        for style in [ButtonStyle::standard(Look::Primary), bev] {
            let a = paint_bytes(96, 56, 2, |c| button(c, &text, AREA, "", &style, Idle));
            let b = paint_bytes(96, 56, 1, |c| {
                button(
                    c,
                    &text,
                    Rect::new(8, 8, 80, 40),
                    "",
                    &style.scaled(2),
                    Idle,
                )
            });
            assert_eq!(a, b);
        }
        let flat3 = ButtonStyle {
            edge: ButtonEdge::Flat { radius: 3 },
            ..bev
        };
        assert_eq!(
            (flat3.scaled(2).edge, flat3.scaled(0)),
            (ButtonEdge::Flat { radius: 6 }, flat3)
        );

        let fa = Rect::new(8, 8, 90, 26);
        let styles = [
            plain_btn,
            ButtonStyle {
                edge: ButtonEdge::Bevelled {
                    thickness: 2,
                    light: 0xffd0d0d0,
                    shadow: 0xff303030,
                },
                ..ButtonStyle::standard(Look::Primary)
            },
            ButtonStyle {
                edge: ButtonEdge::Flat { radius: 5 },
                ..ButtonStyle::standard(Look::Danger)
            },
        ];
        for style in styles {
            for st in [Idle, Hovered, Pressed] {
                let p = paint_bytes(160, 48, 1, |c| button(c, &text, fa, "Go", &style, st));
                let f = paint_bytes(160, 48, 1, |c| {
                    button_faded(c, &text, fa, "Go", &style, st, 1.0)
                });
                assert_eq!(p, f);
            }
        }
        let half = paint_bytes(160, 48, 1, |c| {
            button_faded(c, &text, fa, "", &plain_btn, Idle, 0.5)
        });
        let fc = plain_btn.palette.face(Idle);
        let mid = px(&half, 160, fa.x + 6, fa.centre_y());
        assert!(mid != fc && (mid & 0xff) < (fc & 0xff) && (mid & 0xff) > (GROUND & 0xff));
        assert!(
            painted(|c, t| button_faded(c, t, fa, "Go", &plain_btn, Idle, 0.0)).is_solid(GROUND)
        );
    }

    #[test]
    fn wrapped_button_lines_lead_clipping_and_disabled_state() {
        let plain = ButtonStyle::standard(Look::Plain);
        let style = ButtonStyle {
            label_inset: 6,
            ..plain
        };
        let run = |st: ButtonState, layout: WrappedLabel, area: Rect| {
            let mut lines = Vec::new();
            let frame = TestFrame::paint_text(160, 120, Some(GROUND), |c, t| {
                lines = layout.lines(t, SENTENCE, area.width, &style);
                wrapped_button(c, t, area, SENTENCE, &style, st, layout);
            });
            (frame, lines)
        };
        let layout = WrappedLabel {
            top: 8,
            line_height: 20,
            lead: 0,
        };
        let area = Rect::new(5, 5, 150, 100);
        let (bytes, lines) = run(Idle, layout, area);
        assert!(lines.len() >= 2 && lines.concat().replace(' ', "") == SENTENCE.replace(' ', ""));
        assert_eq!(
            bytes.pixel(area.right() - 3, area.bottom() - 3),
            plain.palette.face(Idle)
        );
        for i in 0..lines.len() as i32 {
            assert!(bytes.holds(
                Rect::new(area.x + 6, area.y + 8 + i * 20, 40, 20),
                plain.label
            ));
        }
        let below_y = area.y + 8 + lines.len() as i32 * 20;
        assert!(!bytes.holds(
            Rect::new(
                area.x + 1,
                below_y,
                area.width - 2,
                area.bottom() - 1 - below_y
            ),
            plain.label
        ));
        assert!(!bytes.holds(
            Rect::new(area.x + 1, area.y + 1, area.width - 2, 7),
            plain.label
        ));

        let marked = WrappedLabel { lead: 28, ..layout };
        let (bytes, m_lines) = run(Idle, marked, area);
        assert!(!bytes.holds(
            Rect::new(area.x + 6, area.y + 8, 28, area.height - 9),
            plain.label
        ));
        assert!(bytes.holds(Rect::new(area.x + 34, area.y + 8, 40, 20), plain.label));
        assert!(m_lines.len() >= lines.len());
        assert_eq!(
            marked.area(area, &style),
            Rect::new(area.x + 34, area.y + 8, area.width - 40, area.height - 8)
        );

        let (bytes, _) = run(Disabled, layout, area);
        assert!(bytes.holds(
            Rect::new(area.x + 6, area.y + 8, 40, 20),
            plain.label_disabled
        ));
        assert!(!bytes.holds(area, plain.label));
        let short = Rect::new(5, 5, 150, 26);
        let (bytes, s_lines) = run(Idle, layout, short);
        assert!(
            s_lines.len() >= 2
                && bytes.holds(Rect::new(short.x + 6, short.y + 8, 40, 18), plain.label)
        );
        let second = Rect::new(short.x + 6, short.y + 28, 140, 20);
        assert!(second.y >= short.bottom() && !bytes.holds(second.inset_xy(0, 3), plain.label));
        assert!(run(Idle, layout, Rect::EMPTY).0.is_solid(GROUND));
    }

    #[test]
    fn sensitive_fields_keep_their_pixels_and_hits_under_a_changed_publication() {
        use seeddesk_ui::appearance::{self, theme::Published, Snapshot};
        use std::sync::Arc;

        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        let text = Text::new().unwrap();
        let area = Rect::new(2, 2, 172, 36);
        let content = super::field_text_area(area);
        let render = |field: &Field, disabled: bool| {
            let input = crate::shown_text::InputFrame::enter();
            let (bytes, lines) = crate::shown_text::recording(vec![], (1, (176, 40)), || {
                // Start with identical pixels. Canvas::clear itself adapts
                // the surrounding window to the high-contrast scheme.
                let mut bytes = GROUND.to_le_bytes().repeat(176 * 40);
                let canvas = &mut Canvas::new(&mut bytes, 176, 40, 1);
                if disabled {
                    super::disabled_field_box(canvas, &text, area, content, field, "Password");
                } else {
                    super::field_box(canvas, &text, area, content, field, false, "Password");
                }
                bytes
            });
            assert_eq!(input.sensitive(), field.is_sensitive());
            assert!(lines.lines().is_empty());
            let hits = (content.x..content.right())
                .step_by(4)
                .map(|x| super::field_index_at(&text, field, content, x))
                .collect::<Vec<_>>();
            (bytes, hits)
        };
        let empty = Field::secret();
        let mut masked = Field::secret();
        masked.set("ilWWä");
        let mut visible = masked.clone();
        visible.set_secret(false);
        let ordinary = Field::new("ilWWä");
        for contrast in [false, true] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.high_contrast = contrast;
            appearance::adopt(snapshot.clone());
            let protected = || {
                [&empty, &masked, &visible].map(|field| [render(field, false), render(field, true)])
            };
            let before = protected();
            let public = render(&ordinary, false);
            let mut changed = appearance::theme::named("paper").unwrap();
            changed.name = snapshot.preferences.theme.as_str().to_owned();
            changed.typography.widgets.shared_text_size = 24.0;
            snapshot.theme = Some(Arc::new(Published {
                accent: snapshot.preferences.accent,
                theme: changed,
            }));
            appearance::adopt(snapshot);
            assert_eq!(theme::text_size(), 24.0);
            for (i, (actual, reference)) in protected()
                .iter()
                .flatten()
                .zip(before.iter().flatten())
                .enumerate()
            {
                let (pixels, _) = actual.0.as_chunks::<4>();
                let (expected, _) = reference.0.as_chunks::<4>();
                let difference = pixels
                    .iter()
                    .zip(expected)
                    .position(|(a, b)| a != b)
                    .map(|p| (p % 176, p / 176));
                assert_eq!(difference, None, "field {i}, high contrast {contrast}");
                assert_eq!(actual.1, reference.1, "field {i}, high contrast {contrast}");
            }
            assert!(render(&ordinary, false) != public);
            assert!(!appearance::TrustedSurface::active());
        }
    }

    #[test]
    fn field_boxes_frames_sunken_hints_scaling_and_hit_testing() {
        let text = Text::new().expect("font");
        let area = Rect::new(2, 2, 120, 24);
        let cnt = area.inset_xy(6, 0);
        let (empty, filled) = (Field::new(""), Field::new("mail"));

        let hint = |c: &mut Canvas| {
            text.draw_in(
                c,
                cnt,
                Align::Left,
                "Search",
                theme::text_size(),
                theme::role_text_muted(),
            );
        };
        let hand = |edge: u32, face: u32, inside: &dyn Fn(&mut Canvas)| {
            paint_bytes(124, 28, 1, |c| {
                c.fill_outlined(area, theme::role_radius(), 1, edge, face);
                inside(c);
            })
        };
        let fbox = |f: &Field, foc| {
            paint_bytes(124, 28, 1, |c| {
                super::field_box(c, &text, area, cnt, f, foc, "Search")
            })
        };
        let dbox = |f: &Field| {
            paint_bytes(124, 28, 1, |c| {
                super::disabled_field_box(c, &text, area, cnt, f, "Search")
            })
        };
        assert_eq!(
            fbox(&empty, false),
            hand(theme::role_field_edge(), theme::role_field(), &hint)
        );
        assert_eq!(
            fbox(&empty, true),
            hand(theme::field_edge_focused(), theme::role_field(), &|c| {
                super::field(c, &text, cnt, &empty, true)
            })
        );
        let filled_box = fbox(&filled, false);
        assert_eq!(
            filled_box,
            hand(theme::role_field_edge(), theme::role_field(), &|c| {
                super::field(c, &text, cnt, &filled, false)
            })
        );
        assert_ne!(
            filled_box,
            hand(theme::role_field_edge(), theme::role_field(), &hint)
        );
        assert_eq!(
            dbox(&empty),
            hand(
                theme::role_field_edge(),
                theme::role_button_disabled(),
                &hint
            )
        );
        let shut = dbox(&filled);
        assert_eq!(
            shut,
            hand(
                theme::role_field_edge(),
                theme::role_button_disabled(),
                &|c| super::field(c, &text, cnt, &filled, false)
            )
        );
        assert_ne!(shut, filled_box);

        let pic2 = |scale: i32, a: Rect, c_rect: Rect, f: &Field, s: &FieldStyle| {
            paint_bytes(248, 56, scale, |c| {
                styled_field_box(c, &text, a, c_rect, f, true, "Find", s)
            })
        };
        let muted = |b: &[u8]| {
            b.as_chunks::<4>()
                .0
                .iter()
                .filter(|p| **p == theme::role_text_muted().to_le_bytes())
                .count()
        };
        let std_f = FieldStyle::standard();
        assert_eq!(muted(&pic2(1, area, cnt, &empty, &std_f)), 0);
        assert!(
            muted(&pic2(
                1,
                area,
                cnt,
                &empty,
                &FieldStyle {
                    hint_with_keys: true,
                    ..std_f
                }
            )) > 0
        );
        let xf = Field::new("x");
        assert_eq!(
            pic2(2, area, Rect::EMPTY, &xf, &std_f),
            pic2(
                1,
                Rect::new(4, 4, 240, 48),
                Rect::EMPTY,
                &xf,
                &std_f.scaled(2)
            )
        );

        let big = Rect::new(4, 4, 160, 36);
        let big_cnt = big.inset_xy(6, 0);
        let drawn_big = |f: &Field, foc, s: &FieldStyle| {
            paint_bytes(168, 44, 1, |c| {
                styled_field_box(c, &text, big, big_cnt, f, foc, "Hint", s)
            })
        };
        let inked = |b: &[u8], col: u32| {
            (big_cnt.y..big_cnt.bottom())
                .flat_map(|y| (big_cnt.x..big_cnt.right()).map(move |x| px(b, 168, x, y)))
                .filter(|&p| p == col)
                .count()
        };
        let style = FieldStyle {
            face: 0xff10_2030,
            edge: 0xff40_5060,
            hovered_edge: 0xff50_6070,
            focused_edge: 0xff30_a070,
            radius: theme::role_radius(),
            ink: 0xffee_ddcc,
            selection: 0xff20_4060,
            caret: 0xff01_0203,
            hint: 0xff88_7766,
            size: 26.0,
            sunken: None,
            hint_with_keys: false,
            edge_width: 1,
        };
        let hinted = drawn_big(&empty, false, &style);
        assert_eq!(
            (
                px(&hinted, 168, big.centre_x(), big.y),
                px(&hinted, 168, big.x + 2, big.centre_y())
            ),
            (style.edge, style.face)
        );
        assert!(inked(&hinted, style.hint) > 0);
        let written = Field::new("HHHH");
        let focused = drawn_big(&written, true, &style);
        assert_eq!(px(&focused, 168, big.centre_x(), big.y), style.focused_edge);
        assert!(
            inked(&focused, style.ink)
                > inked(
                    &drawn_big(
                        &written,
                        true,
                        &FieldStyle {
                            size: 13.0,
                            ..style
                        }
                    ),
                    style.ink
                )
        );
        assert_eq!(
            paint_bytes(168, 44, 1, |c| super::field_box(
                c, &text, big, big_cnt, &written, false, "Hint"
            )),
            drawn_big(&written, false, &std_f),
        );

        let bevel = Bevel {
            thickness: 2,
            light: 0xffee_eeee,
            shadow: 0xff11_1111,
        };
        let sunken = FieldStyle {
            face: 0xff10_2030,
            edge: 0xff40_5060,
            focused_edge: 0xff30_a070,
            hint: 0xff88_7766,
            sunken: Some(bevel),
            hint_with_keys: true,
            ..std_f
        };
        let resting = drawn_big(&empty, false, &sunken);
        let pts = [
            (big.centre_x(), big.y + 1),
            (big.x, big.y),
            (big.centre_x(), big.bottom() - 1),
            (big.right() - 2, big.centre_y()),
            (big.x + 3, big.centre_y()),
        ];
        let got: Vec<_> = pts
            .into_iter()
            .map(|(x, y)| px(&resting, 168, x, y))
            .collect();
        assert_eq!(
            got,
            [
                bevel.shadow,
                bevel.shadow,
                bevel.light,
                bevel.light,
                sunken.face
            ]
        );
        assert!(inked(&resting, sunken.hint) > 0);
        let typing = drawn_big(&empty, true, &sunken);
        assert_eq!(
            (
                px(&typing, 168, big.centre_x(), big.y),
                px(&typing, 168, big.centre_x(), big.y + 1)
            ),
            (sunken.focused_edge, bevel.shadow)
        );
        assert!(inked(&typing, sunken.hint) > 0);
        assert_eq!(
            inked(
                &drawn_big(
                    &empty,
                    true,
                    &FieldStyle {
                        hint_with_keys: false,
                        ..sunken
                    }
                ),
                sunken.hint
            ),
            0
        );
        assert_eq!(
            inked(&drawn_big(&Field::new("12"), false, &sunken), sunken.hint),
            0
        );

        let fa = Rect::new(8, 8, 120, 26);
        let sb = Bevel {
            thickness: 2,
            light: 0xffd0_d0d0,
            shadow: 0xff30_3030,
        };
        let sf = FieldStyle {
            face: 0xff10_2030,
            edge: 0xff40_4040,
            hovered_edge: 0xff80_8080,
            focused_edge: 0xff20_60c0,
            sunken: Some(sb),
            ..std_f
        };
        let ff = |foc, hov, st: &FieldStyle, alpha| {
            painted(|c, _| field_frame(c, fa, st, foc, hov, alpha))
        };
        let top = |f: &TestFrame| f.pixel(fa.centre_x(), fa.y);
        let r = ff(false, false, &sf, 1.0);
        assert_eq!(
            (
                top(&r),
                r.pixel(fa.centre_x(), fa.bottom() - 1),
                r.pixel(fa.centre_x(), fa.centre_y())
            ),
            (sb.shadow, sb.light, sf.face)
        );
        assert_eq!(top(&ff(true, true, &sf, 1.0)), sf.focused_edge);
        let p = ff(false, true, &sf, 1.0);
        assert_eq!(
            (top(&p), p.pixel(fa.centre_x(), fa.y + 1)),
            (sf.hovered_edge, sb.shadow)
        );
        assert_eq!(
            top(&ff(
                false,
                true,
                &FieldStyle {
                    hovered_edge: sf.edge,
                    ..sf
                },
                1.0
            )),
            sb.shadow
        );
        assert!(ff(true, false, &sf, 0.0).is_solid(GROUND));

        let flat_f = FieldStyle {
            radius: 6,
            sunken: None,
            ..sf
        };
        for (foc, hov, exp) in [
            (false, false, flat_f.edge),
            (false, true, flat_f.hovered_edge),
            (true, true, flat_f.focused_edge),
        ] {
            assert_eq!(top(&ff(foc, hov, &flat_f, 1.0)), exp);
        }
        assert_eq!(
            ff(false, false, &flat_f, 1.0).pixel(fa.centre_x(), fa.centre_y()),
            flat_f.face
        );
        assert!(ff(true, false, &flat_f, 0.0).is_solid(GROUND));

        let state = Field::new("Bilder und Dokumente");
        let hit_area = Rect::new(10, 0, 400, 30);
        let large = FieldStyle {
            size: 24.0,
            ..std_f
        };
        let x = hit_area.x + text.caret_offset(state.text(), large.size, 6);
        assert_eq!(large.index_at(&text, &state, hit_area, x), 6);
        assert!(super::field_index_at(&text, &state, hit_area, x) > 6);
    }
}
