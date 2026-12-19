//! Command-table adapter for the shared reorder policy.
use super::{Command, Shortcut, Table};
use crate::{
    icon::Common,
    keys::Key,
    reorder::{self, Axis, Move},
};

pub const BACKWARD: u32 = 0xfffc_fe00; // theme-ratchet: content
pub const FORWARD: u32 = BACKWARD + 1;

pub fn commands(axis: Axis, selected: Option<usize>, count: usize, item: &str) -> Table<u32> {
    let Some(selected) = selected else {
        return Table::new([]);
    };
    let directions = match axis {
        Axis::Horizontal => [
            (BACKWARD, Key::Left, "left", Common::ChevronLeft),
            (FORWARD, Key::Right, "right", Common::ChevronRight),
        ],
        Axis::Vertical => [
            (BACKWARD, Key::Up, "up", Common::ChevronUp),
            (FORWARD, Key::Down, "down", Common::ChevronDown),
        ],
    };
    Table::new(directions.map(|(action, key, direction, icon)| {
        let shortcut = Shortcut::named(key).ctrl().shift();
        Command::new(
            action,
            crate::localization::format_with_detail(
                match direction {
                    "left" => "order.left",
                    "right" => "order.right",
                    "up" => "order.up",
                    _ => "order.down",
                },
                &[("item", item)],
                match direction {
                    "left" => "order.left.heading",
                    "right" => "order.right.heading",
                    "up" => "order.up.heading",
                    _ => "order.down.heading",
                },
                item,
            ),
            icon,
        )
        .group(crate::localization::text("Order"))
        .shortcut(shortcut)
        .shortcut(shortcut.logo())
        .enabled(movement(action, axis, selected, count).is_some())
    }))
}

pub fn movement(action: u32, axis: Axis, selected: usize, count: usize) -> Option<Move> {
    let key = match (action, axis) {
        (BACKWARD, Axis::Horizontal) => Key::Left,
        (FORWARD, Axis::Horizontal) => Key::Right,
        (BACKWARD, Axis::Vertical) => Key::Up,
        (FORWARD, Axis::Vertical) => Key::Down,
        _ => return None,
    };
    reorder::key(
        key,
        seeddesk_ui::TextFieldModifiers {
            control: true,
            shift: true,
            ..Default::default()
        },
        selected,
        count,
        axis,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shortcuts_and_enabled_states_follow_the_shared_reorder_policy() {
        for axis in [Axis::Horizontal, Axis::Vertical] {
            for selected in 0..4 {
                let table = commands(axis, Some(selected), 3, "item");
                for key in [Key::Up, Key::Down, Key::Left, Key::Right] {
                    for mask in 0..16 {
                        let modifiers = seeddesk_ui::TextFieldModifiers {
                            control: mask & 1 != 0,
                            shift: mask & 2 != 0,
                            alt: mask & 4 != 0,
                            logo: mask & 8 != 0,
                        };
                        let (press, symbol) = super::super::press(key, None, modifiers);
                        let actual = table
                            .matching(&press, symbol)
                            .filter(|entry| entry.enabled)
                            .and_then(|entry| movement(entry.action, axis, selected, 3));
                        assert_eq!(actual, reorder::key(key, modifiers, selected, 3, axis));
                    }
                }
            }
        }
        assert!(commands(Axis::Vertical, None, 3, "item")
            .commands
            .is_empty());
    }
}
