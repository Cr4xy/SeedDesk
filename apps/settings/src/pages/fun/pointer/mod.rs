//! The Pointer group of the Fun page: playful things the pointer does, one
//! section each.

use super::model::Group;

mod comet;
mod companion;
mod dizzy;
mod sleep;
mod swing;

pub(super) fn group() -> Group {
    Group {
        id: "pointer-heading",
        title: "Pointer",
        sections: vec![
            Box::new(swing::Swing::default()),
            Box::new(sleep::Sleep),
            Box::new(dizzy::Dizzy),
            Box::new(comet::Comet),
            Box::new(companion::Companion),
        ],
        closing: Some((
            "pointer-coverage",
            "Reduce motion on the Accessibility page keeps the pointer still. Pointers that programs draw themselves join in with none of this.",
        )),
    }
}
