//! The Windows group of the Fun page: playful things windows do, one section
//! each.

use super::model::{Change, Group};
use seeddesk_ui::appearance::{Preferences, WindowFun};

mod swing;
mod throw;

pub(super) fn fun_change(change: impl FnOnce(&mut WindowFun) + 'static) -> Change {
    Box::new(move |preferences: &mut Preferences| {
        let mut fun = preferences.window_fun.bounded();
        change(&mut fun);
        preferences.window_fun = fun;
    })
}

pub(super) fn group() -> Group {
    Group {
        id: "windows-heading",
        title: "Windows",
        sections: vec![Box::new(swing::Swing), Box::new(throw::Throw)],
        closing: Some((
            "windows-coverage",
            "Reduce motion, Screen effects turned off and High contrast on the Accessibility page keep windows still.",
        )),
    }
}
