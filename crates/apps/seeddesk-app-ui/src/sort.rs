//! Generic ordering shared by tables and read-only listings.
use std::cmp::Ordering;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort<C> {
    pub column: C,
    pub ascending: bool,
}

impl<C: Copy + PartialEq> Sort<C> {
    #[must_use]
    pub const fn new(column: C, ascending: bool) -> Self {
        Self { column, ascending }
    }

    /// Toggles sort direction if column is already active; otherwise selects column starting in
    /// ascending_first (typically true for names, false for numbers/dates).
    #[must_use]
    pub fn toggled(self, column: C, ascending_first: bool) -> Self {
        if self.column == column {
            Self::new(column, !self.ascending)
        } else {
            Self::new(column, ascending_first)
        }
    }

    #[must_use]
    pub fn order(self, ascending: std::cmp::Ordering) -> std::cmp::Ordering {
        if self.ascending {
            ascending
        } else {
            ascending.reverse()
        }
    }

    #[must_use]
    pub fn sorted(self, columns: &[C]) -> Option<Sorted> {
        columns
            .iter()
            .position(|column| *column == self.column)
            .map(|column| Sorted {
                column,
                ascending: self.ascending,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sorted {
    pub column: usize,
    pub ascending: bool,
}

impl<C: Default> Default for Sort<C> {
    fn default() -> Self {
        Self {
            column: C::default(),
            ascending: true,
        }
    }
}

/// Compare two names the way a person reads them: without regard for case,
/// and with runs of digits compared as the numbers they are, so `photo2`
/// comes before `photo10`.
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    let mut left_chars = left.chars().peekable();
    let mut right_chars = right.chars().peekable();
    loop {
        match (left_chars.peek().copied(), right_chars.peek().copied()) {
            (None, None) => return left.cmp(right),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(one), Some(other)) => {
                if one.is_ascii_digit() && other.is_ascii_digit() {
                    let first = take_number(&mut left_chars);
                    let second = take_number(&mut right_chars);
                    match first.cmp(&second) {
                        Ordering::Equal => {}
                        other => return other,
                    }
                } else {
                    left_chars.next();
                    right_chars.next();
                    match fold(one).cmp(&fold(other)) {
                        Ordering::Equal => {}
                        other => return other,
                    }
                }
            }
        }
    }
}

/// Folds case and Latin diacritics via search::unaccented (using the first char for ligatures like
/// æ) so Ärger sorts before Zebra without a full collation table; folded ties are broken by raw
/// bytes to keep the order total.
fn fold(character: char) -> char {
    let lowered = character.to_lowercase().next().unwrap_or(character);
    crate::search::unaccented(lowered)
        .and_then(|plain| plain.chars().next())
        .unwrap_or(lowered)
}

/// Reads a leading digit run as a u128, clamping overflow to the maximum u128 so hash-named files
/// sort deterministically against neighbors.
fn take_number(chars: &mut std::iter::Peekable<std::str::Chars>) -> u128 {
    let mut value: u128 = 0;
    let mut leading = true;
    while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
        chars.next();
        if leading && digit == 0 && value == 0 {
            continue;
        }
        leading = false;
        value = value.saturating_mul(10).saturating_add(u128::from(digit));
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_ordered_the_way_they_are_read() {
        assert_eq!(natural_cmp("photo2", "photo10"), Ordering::Less);
        assert_eq!(natural_cmp("photo10", "photo9"), Ordering::Greater);
        assert_eq!(
            natural_cmp("apple", "Banana"),
            Ordering::Less,
            "case is not the order"
        );
        assert_eq!(natural_cmp("a", "ab"), Ordering::Less);
        assert_eq!(natural_cmp("", ""), Ordering::Equal);
        assert_eq!(natural_cmp("Ärger", "Zebra"), Ordering::Less);
        assert_eq!(natural_cmp("Ärger", "Arbeit"), Ordering::Greater);
        assert_eq!(natural_cmp("Öl", "Ordner"), Ordering::Less);
        assert_eq!(natural_cmp("Öl", "Obst"), Ordering::Greater);
        assert_eq!(natural_cmp("Straße", "Strasse"), Ordering::Less);
        // Tie-break folded equals by raw bytes to keep identical listings from reordering between
        // refreshes.
        assert_eq!(natural_cmp("img007", "img7"), Ordering::Less);
        assert_eq!(natural_cmp("Album", "album"), Ordering::Less);
        assert_eq!(natural_cmp("album", "Album"), Ordering::Greater);
        // A run of digits longer than any number still orders, one way round
        // and then the other, rather than overflowing on the way.
        let many_nines = "9".repeat(60);
        let many_ones = "1".repeat(60);
        assert_eq!(
            natural_cmp(&many_nines, &many_ones),
            natural_cmp(&many_ones, &many_nines).reverse()
        );
    }
}
