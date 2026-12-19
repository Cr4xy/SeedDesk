//! The Keyboard group of the Fun page: playful things typing does, one
//! section each.

use super::model::Group;

mod sparks;

pub(super) fn group() -> Group {
    Group {
        id: "keyboard-heading",
        title: "Keyboard",
        sections: vec![Box::new(sparks::Sparks)],
        closing: Some((
            "keyboard-coverage",
            "Sparks fly only when a key moves the text cursor of a program that tells SeedDesk where its cursor is. While the cursor stands still, as it does at password prompts that show nothing as you type, keys throw no sparks and are not counted. A password prompt in a terminal that shows a mark for every key does throw them. Fields that a program marks as password fields, the lock screen and SeedDesk's own fields never do. Screenshots and recordings leave them out. Reduce motion, high contrast and turning off screen effects keep them away.",
        )),
    }
}
