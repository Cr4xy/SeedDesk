//! Draws Mutator controls via seeddesk_ui::appearance::skin using Look values from Mutator palette
//! roles while layout and actions remain the window's. Original's standard skins reproduce the
//! pre-skin window appearance exactly.

pub mod looks;
pub mod motion;

use crate::{Area, Canvas, CanvasPainter, Font};
use seeddesk_ui::appearance::skin::{self, Area as SkinArea, Kind, Look, Painter, State};
use seeddesk_ui::appearance::theme::{self, Theme};

pub use skin::TitleControl;

pub struct Skin<'p, 'c> {
    painter: CanvasPainter<'p, 'c>,
}

pub fn on<'p, 'c>(canvas: &'p mut Canvas<'c>) -> Skin<'p, 'c> {
    Skin {
        painter: CanvasPainter::new(canvas),
    }
}

pub fn skin_area(area: Area) -> SkinArea {
    SkinArea::new(area.x, area.y, area.width, area.height)
}

impl<'p, 'c> Skin<'p, 'c> {
    #[must_use]
    pub fn font(self, font: &'p Font) -> Self {
        Self {
            painter: self.painter.with_font(font),
        }
    }

    /// Cuts the control to the rows from `top` up to but not including
    /// `bottom`, as everything in a scrolling band is cut.
    #[must_use]
    pub fn rows(self, top: i32, bottom: i32) -> Self {
        Self {
            painter: self.painter.with_rows(top, bottom),
        }
    }

    fn ask(
        &mut self,
        kind: Kind,
        at: Area,
        look: &Look,
        state: State,
        draw: impl FnOnce(&mut dyn Painter, &Theme, SkinArea),
    ) {
        let theme = theme::current();
        #[cfg(any(test, feature = "test-support"))]
        asked::record(kind, at, look, state);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = (kind, state, look);
        draw(&mut self.painter, &theme, skin_area(at));
    }

    pub fn button(mut self, at: Area, look: &Look, state: State) {
        self.ask(Kind::Button, at, look, state, |painter, theme, area| {
            skin::button(painter, theme, area, look, state);
        });
    }

    pub fn field(mut self, at: Area, look: &Look, state: State) {
        self.ask(Kind::Field, at, look, state, |painter, theme, area| {
            skin::field(painter, theme, area, look, state);
        });
    }

    pub fn field_selection(mut self, at: Area, look: &Look) {
        self.ask(
            Kind::Field,
            at,
            look,
            State::REST,
            |painter, theme, area| {
                skin::field::selection(painter, theme, area, look);
            },
        );
    }

    pub fn field_caret(mut self, at: Area, look: &Look) {
        crate::international::record_caret(at);
        self.ask(
            Kind::Field,
            at,
            look,
            State::REST,
            |painter, theme, area| {
                skin::field::caret(painter, theme, area, look);
            },
        );
    }

    pub fn check_box(mut self, at: Area, look: &Look, state: State) {
        self.ask(Kind::CheckBox, at, look, state, |painter, theme, area| {
            skin::check_box(painter, theme, area, look, state);
        });
    }

    pub fn switch(mut self, at: Area, look: &Look, state: State) {
        self.ask(Kind::Switch, at, look, state, |painter, theme, area| {
            skin::switch(painter, theme, area, look, state);
        });
    }

    pub fn tab(mut self, at: Area, look: &Look, state: State) {
        self.ask(Kind::Tab, at, look, state, |painter, theme, area| {
            skin::tab(painter, theme, area, look, state);
        });
    }

    pub fn scrollbar(mut self, at: Area, thumb: Area, look: &Look, state: State) {
        self.ask(Kind::Scrollbar, at, look, state, |painter, theme, area| {
            skin::scrollbar(painter, theme, area, skin_area(thumb), look, state);
        });
    }

    /// A progress track over `at` with the first `filled` logical pixels of
    /// it done.
    pub fn progress(mut self, at: Area, filled: i32, look: &Look) {
        self.ask(
            Kind::Progress,
            at,
            look,
            State::REST,
            |painter, theme, area| {
                skin::progress(painter, theme, area, filled, look);
            },
        );
    }

    pub fn card(mut self, at: Area, look: &Look, state: State) {
        self.ask(Kind::Card, at, look, state, |painter, theme, area| {
            skin::card(painter, theme, area, look, state);
        });
    }

    pub fn chat_bubble(mut self, at: Area, look: &Look, state: State) {
        self.ask(Kind::ChatBubble, at, look, state, |painter, theme, area| {
            skin::chat_bubble(painter, theme, area, look, state);
        });
    }

    pub fn menu_panel(mut self, at: Area, look: &Look) {
        self.ask(
            Kind::MenuPanel,
            at,
            look,
            State::REST,
            |painter, theme, area| {
                skin::menu_panel(painter, theme, area, look);
            },
        );
    }

    pub fn menu_item(mut self, at: Area, look: &Look, state: State) {
        self.ask(Kind::MenuItem, at, look, state, |painter, theme, area| {
            skin::menu_item(painter, theme, area, look, state);
        });
    }

    pub fn dialog(mut self, at: Area, look: &Look) {
        self.ask(
            Kind::Dialog,
            at,
            look,
            State::REST,
            |painter, theme, area| {
                skin::dialog(painter, theme, area, look);
            },
        );
    }

    pub fn tooltip(mut self, at: Area, look: &Look) {
        self.ask(
            Kind::Tooltip,
            at,
            look,
            State::REST,
            |painter, theme, area| {
                skin::tooltip(painter, theme, area, look);
            },
        );
    }

    pub fn popup(mut self, at: Area, look: &Look) {
        self.ask(
            Kind::Popup,
            at,
            look,
            State::REST,
            |painter, theme, area| {
                skin::popup(painter, theme, area, look);
            },
        );
    }

    /// A title bar over `at` with its window controls, each drawn with its
    /// mark. The bar's own words are the window's to set beside them.
    pub fn title_bar(mut self, at: Area, look: &Look, controls: &[TitleControl]) {
        self.ask(
            Kind::TitleBar,
            at,
            look,
            State::REST,
            |painter, theme, area| {
                skin::title_bar(painter, theme, area, look, controls, true);
            },
        );
    }

    pub fn title_button(mut self, control: &TitleControl) {
        let at = Area {
            x: control.area.x,
            y: control.area.y,
            width: control.area.width,
            height: control.area.height,
        };
        self.ask(
            Kind::TitleButton,
            at,
            &control.look,
            control.state,
            |painter, theme, _| {
                skin::title_button(painter, theme, control);
            },
        );
    }
}

/// What the window asked its skins for, for tests: every control drawn on
/// this thread while a recording runs, with its kind, where it stood, its
/// look and its state.
#[cfg(any(test, feature = "test-support"))]
pub mod asked {
    use super::{Area, Kind, Look, State};
    use std::cell::RefCell;

    #[derive(Clone, Debug, PartialEq)]
    pub struct Asked {
        pub kind: Kind,
        pub area: Area,
        pub look: Look,
        pub state: State,
    }

    thread_local! {
        static ASKED: RefCell<Option<Vec<Asked>>> = const { RefCell::new(None) };
    }

    pub(super) fn record(kind: Kind, area: Area, look: &Look, state: State) {
        ASKED.with(|asked| {
            if let Some(asked) = asked.borrow_mut().as_mut() {
                asked.push(Asked {
                    kind,
                    area,
                    look: *look,
                    state,
                });
            }
        });
    }

    pub fn recording<T>(draw: impl FnOnce() -> T) -> (T, Vec<Asked>) {
        let outer = ASKED.with(|asked| asked.borrow_mut().replace(Vec::new()));
        let result = draw();
        let recorded = ASKED.with(|asked| std::mem::replace(&mut *asked.borrow_mut(), outer));
        (result, recorded.unwrap_or_default())
    }
}
