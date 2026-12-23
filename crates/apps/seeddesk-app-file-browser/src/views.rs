//! Directory view modes (List, Preview, Grid). Switching views changes only item geometry and
//! preview detail; listing, ordering, and open behavior remain identical.

use crate::theme;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    List,
    Preview,
    Grid,
}

impl View {
    /// Every view, in the order the buttons that choose them are drawn.
    pub const ALL: [Self; 3] = [Self::List, Self::Preview, Self::Grid];

    /// The mark on the button that chooses it. Every one of them is checked
    /// against the compiled-in font by a test in [`crate::paint`].
    pub const fn icon(self) -> &'static str {
        match self {
            Self::List => "\u{2630}",
            Self::Preview => "\u{25a4}",
            Self::Grid => "\u{25a6}",
        }
    }

    pub const fn tiled(self) -> bool {
        matches!(self, Self::Grid)
    }

    pub fn row_height(self) -> i32 {
        match self {
            Self::List => theme::row_height(),
            Self::Preview => theme::preview_row_height(),
            Self::Grid => theme::role_tile_height(),
        }
    }

    pub fn tile_width(self) -> i32 {
        theme::role_tile_width()
    }

    /// Rows scrolled per wheel notch: scaled per view (3 in List, 1 in Preview/Grid) so one notch
    /// covers roughly the same physical distance.
    pub const fn wheel_rows(self) -> isize {
        match self {
            Self::List => 3,
            Self::Preview | Self::Grid => 1,
        }
    }

    /// What a saved document calls this view, whatever the language.
    pub const fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Preview => "preview",
            Self::Grid => "grid",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.name() == name)
    }

    pub const fn digit(self) -> &'static str {
        match self {
            Self::List => "1",
            Self::Preview => "2",
            Self::Grid => "3",
        }
    }

    pub fn of_digit(typed: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.digit() == typed)
    }
}

#[cfg(test)]
mod tests {
    use super::View;
    use crate::theme;

    #[test]
    fn every_view_is_marked_and_reachable_by_one_digit() {
        let mut seen = Vec::new();
        for view in View::ALL {
            assert!(!view.icon().is_empty());
            assert_eq!(View::of_digit(view.digit()), Some(view));
            assert!(!seen.contains(&view.digit()), "two views share a digit");
            seen.push(view.digit());
        }
        assert_eq!(View::of_digit("9"), None);
        assert_eq!(View::default(), View::List);
    }

    #[test]
    fn one_notch_of_a_wheel_moves_about_the_same_distance_in_every_view() {
        for view in View::ALL {
            let distance = view.wheel_rows() * isize::try_from(view.row_height()).expect("a row");
            // A notch is somewhere between a few lines of text and one row of
            // tiles, which is as close as views this different can be brought.
            assert!(
                (24..=isize::try_from(theme::role_tile_height()).expect("a tile"))
                    .contains(&distance),
                "the {view:?} view moves {distance} pixels a notch"
            );
        }
    }

    #[test]
    fn the_views_differ_in_how_much_room_one_entry_gets() {
        assert!(View::Grid.tiled());
        assert!(!View::Preview.tiled());
        assert!(!View::List.tiled());
        assert!(View::Preview.row_height() > View::List.row_height());
        assert!(View::Grid.row_height() > View::Preview.row_height());
    }
}
