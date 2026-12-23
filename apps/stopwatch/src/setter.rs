//! Countdown settings panel defined once via seeddesk-app-layout::Tree, driving layout, painting,
//! hit-testing, Point at..., and inventory together while the rest of the window draws directly.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_layout::{Host, Insets, Length, Tree};
use seeddesk_app_widgets::date_picker;
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_ui::ButtonState;

use crate::app::{self, App, Focus, Target, PRESETS};
use crate::format;
use crate::locale::text;
use crate::theme;

pub const DEFINITION: WidgetSource = widget_source!(Definition);

/// The stable identity of the label in front of the name's line, which the
/// window looks its width up by.
const NAME_LABEL_ID: &str = "countdown-name-label";

#[derive(Clone, Debug, PartialEq)]
pub struct Setter {
    pub area: Rect,
    pub tree: Tree<Target>,
}

impl Setter {
    #[must_use]
    pub fn new(app: &App, area: Rect) -> Self {
        let mut tree = describe(app, area.width);
        tree.place(&app.text, area, &Face::at_rest(app));
        Self { area, tree }
    }

    #[must_use]
    pub fn height(app: &App, width: i32) -> i32 {
        describe(app, width).natural_size(&app.text, width).1
    }

    fn at(&self, target: Target) -> Rect {
        self.tree.rect(&target).unwrap_or(Rect::EMPTY)
    }

    /// The line a countdown's length is typed into.
    #[must_use]
    pub fn field(&self) -> Rect {
        self.at(Target::Field)
    }

    #[cfg(test)]
    #[must_use]
    pub fn name_field(&self) -> Rect {
        self.at(Target::NameField)
    }

    #[cfg(test)]
    #[must_use]
    pub fn name_label(&self) -> Rect {
        self.tree.rect_by_id(NAME_LABEL_ID).unwrap_or(Rect::EMPTY)
    }

    /// Where one of [`PRESETS`] stands, whether or not it is scrolled into
    /// sight.
    #[cfg(test)]
    #[must_use]
    pub fn chip(&self, index: usize) -> Rect {
        self.at(Target::Preset(index))
    }

    /// The part of one of [`PRESETS`] the window shows.
    #[cfg(test)]
    #[must_use]
    pub fn shown_chip(&self, index: usize) -> Rect {
        self.tree
            .visible(&Target::Preset(index))
            .unwrap_or(Rect::EMPTY)
    }

    /// Where the line's words stand, which its caret is placed in.
    #[must_use]
    pub fn words(&self, focus: Focus) -> Rect {
        self.tree
            .field_content(&match focus {
                Focus::Length => Target::Field,
                Focus::Name => Target::NameField,
            })
            .unwrap_or(Rect::EMPTY)
    }

    #[must_use]
    pub fn preset_bar(&self) -> Scrollbar {
        self.tree
            .scrollbar(&Target::PresetThumb)
            .map_or(Scrollbar::NONE, |(bar, _)| bar)
    }

    #[must_use]
    pub fn preset_extent(&self) -> Extent {
        self.tree
            .scrollbar(&Target::PresetThumb)
            .map_or_else(Extent::default, |(_, extent)| extent)
    }

    #[cfg(test)]
    #[must_use]
    pub fn preset_view(&self) -> Rect {
        self.tree
            .viewport(&Target::PresetThumb)
            .unwrap_or(Rect::EMPTY)
    }
}

fn describe(app: &App, width: i32) -> Tree<Target> {
    let gap = theme::role_gap();
    let pad = theme::role_padding();
    let label_size = theme::text_size();
    let name_label_w = app.text.measure(text(app::NAME_LABEL), label_size);
    let set_label_w = app.text.measure(text(app::SET_LABEL), label_size);
    let min_hint_w = app
        .text
        .measure("5m · 90s · 1:30", theme::small_text_size());
    let inner = width - pad * 2;
    let show_hint = inner >= name_label_w + set_label_w + 150 + 150 + gap * 4 + min_hint_w;
    let mut tree = Tree::new();
    tree.padding(Insets::xy(pad, gap), |inside| {
        inside.column(gap, |column| {
            column
                .row(gap, |line| {
                    line.label(text(app::NAME_LABEL))
                        .role("heading")
                        .colour(theme::role_text_muted())
                        .id(NAME_LABEL_ID)
                        .sources(&[DEFINITION]);
                    line.field(Target::NameField)
                        .width(Length::Fill(5))
                        .min_width(110)
                        .max_width(theme::name_field_width())
                        .sources(&[DEFINITION, app::NAMING_ACTION]);
                    line.label(text(app::SET_LABEL))
                        .role("heading")
                        .colour(theme::role_text_muted())
                        .sources(&[DEFINITION]);
                    line.field(Target::Field)
                        .width(Length::Fill(5))
                        .min_width(120)
                        .max_width(theme::field_width())
                        .picker(Target::PickLength, format::LENGTH)
                        .sources(&[DEFINITION, app::TYPING_ACTION]);
                    if show_hint {
                        line.label(text(format::DURATION_HINT))
                            .size(theme::small_text_size())
                            .colour(theme::role_text_muted())
                            .width(Length::Fill(1))
                            .sources(&[DEFINITION]);
                    }
                })
                .fixed_height(theme::field_height());
            column
                .scroll(app.preset_scroll, |scroll| {
                    scroll.wrap(gap, gap, |chips| {
                        for (index, (label, _)) in PRESETS.iter().enumerate() {
                            chips
                                .button(Target::Preset(index), text(label))
                                .style(theme::chip())
                                .fixed_width(theme::chip_width())
                                .fixed_height(theme::button_height())
                                .id(format!("countdown-preset-{index}"))
                                .sources(&[DEFINITION, app::PRESET_ACTION]);
                        }
                    });
                })
                .key(Target::PresetThumb)
                .scrollbar(text("Preset scrollbar"))
                .fill_height();
        });
    })
    .named(text("The countdown's settings"), "group")
    .background(theme::role_panel())
    .rule_above(theme::role_divider())
    .sources(&[DEFINITION]);
    tree
}

/// What the panel's tree asks of the window: how its controls stand and
/// what its lines hold.
pub struct Face<'a> {
    app: &'a App,
    hovered: Option<Target>,
}

impl<'a> Face<'a> {
    #[must_use]
    pub const fn new(app: &'a App, hovered: Option<Target>) -> Self {
        Self { app, hovered }
    }

    #[must_use]
    pub const fn at_rest(app: &'a App) -> Self {
        Self::new(app, None)
    }
}

impl Host<Target> for Face<'_> {
    fn state(&self, key: &Target) -> ButtonState {
        let enabled = match key {
            Target::Preset(_) => self.app.clock_controls_ready(),
            _ => true,
        };
        self.app.buttons.state(key, self.hovered.as_ref(), enabled)
    }

    fn focused(&self, key: &Target) -> bool {
        match key {
            Target::Field => self.app.focus == Some(Focus::Length),
            Target::NameField => self.app.focus == Some(Focus::Name),
            _ => false,
        }
    }

    fn field(&self, key: &Target) -> Option<&Field> {
        match key {
            Target::Field => Some(&self.app.field),
            Target::NameField => Some(&self.app.name_field),
            _ => None,
        }
    }

    fn picker_open(&self, _key: &Target) -> bool {
        self.app.picker.is_open()
    }

    fn picker_words(&self, _key: &Target) -> date_picker::Words {
        self.app.picker.words().into_owned()
    }

    fn lit(&self, key: &Target) -> bool {
        *key == Target::PresetThumb
            && (self.hovered == Some(Target::PresetThumb) || self.app.preset_scroll.held())
    }
}
