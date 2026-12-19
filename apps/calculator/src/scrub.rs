//! Scrubs numeric literals in-place when scrolling over a digit, carrying across places by that
//! digit's magnitude. Never flips sign (leading `-` belongs to the surrounding expression, so
//! values clamp at zero) and ignores digits inside identifiers like `log2`.

/// The line with the number around byte `index` moved by `notches` of the
/// place the character at `index` stands in, and where the caret now stands
/// — or nothing, when there is no number there to change.
pub fn scrubbed(text: &str, index: usize, notches: i64, caret: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let is_number = |byte: u8| byte.is_ascii_digit() || byte == b'.';
    // Only a digit has a place to count in; the point between them is
    // somewhere a pointer passes on its way to one.
    if notches == 0 || !bytes.get(index).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let mut start = index;
    while start > 0 && is_number(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = index;
    while end < bytes.len() && is_number(bytes[end]) {
        end += 1;
    }
    // Digits written straight after a letter are part of a name.
    if start > 0 && (bytes[start - 1].is_ascii_alphabetic() || bytes[start - 1] == b'_') {
        return None;
    }
    let written = &text[start..end];
    if written.matches('.').count() > 1 || !written.bytes().any(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let point = written.find('.').unwrap_or(written.len());
    let decimals = written.len() - (point + 1).min(written.len());
    // The place of the digit under the pointer, in units of the last
    // decimal written.
    let at = index - start;
    let from_the_right = if at < point {
        point - 1 - at + decimals
    } else {
        point + decimals - at
    };
    let digits: String = written.chars().filter(char::is_ascii_digit).collect();
    let value: i128 = digits.parse().ok()?;
    let step = 10_i128.checked_pow(u32::try_from(from_the_right).ok()?)?;
    let moved = value
        .checked_add(step.checked_mul(i128::from(notches))?)?
        .max(0);
    let mut new = moved.to_string();
    if decimals > 0 {
        if new.len() <= decimals {
            new = format!("{}{new}", "0".repeat(decimals + 1 - new.len()));
        }
        new.insert(new.len() - decimals, '.');
    }
    // A number that was written with a point and nothing before it keeps
    // being written that way, as `.5` rather than `0.5`.
    if written.starts_with('.') {
        if let Some(rest) = new.strip_prefix('0') {
            new = rest.to_owned();
        }
    }
    if written.ends_with('.') && decimals == 0 {
        new.push('.');
    }
    let line = format!("{}{new}{}", &text[..start], &text[end..]);
    let caret = if caret >= end {
        caret + new.len() - written.len()
    } else {
        caret.min(start + new.len())
    };
    Some((line, caret))
}

#[cfg(test)]
mod tests {
    use super::scrubbed;

    fn turn(text: &str, at: &str, notches: i64) -> Option<String> {
        let index = text.find(at).expect("the place is in the line");
        scrubbed(text, index, notches, text.len()).map(|(line, _)| line)
    }

    #[test]
    fn the_digit_under_the_pointer_moves_by_its_own_place() {
        let julia = "escape(w^2 - 0.8 + 0.156i, w, z, 300)";
        for (at, notches, expected) in [
            ("6i", 1, "escape(w^2 - 0.8 + 0.157i, w, z, 300)"),
            ("56i", -2, "escape(w^2 - 0.8 + 0.136i, w, z, 300)"),
            ("300", 1, "escape(w^2 - 0.8 + 0.156i, w, z, 400)"),
            ("0.8 ", 3, "escape(w^2 - 3.8 + 0.156i, w, z, 300)"),
        ] {
            assert_eq!(turn(julia, at, notches).as_deref(), Some(expected), "{at}");
        }
    }

    #[test]
    fn counting_carries_and_stops_at_nought() {
        for (text, at, notches, expected) in [
            ("x + 0.99", "9", 1, "x + 1.09"),
            ("x + 0.99", "99", 2, "x + 1.19"),
            ("x + 0.05", "5", -9, "x + 0.00"),
            ("sum(1/n, n, 1, 9)", "9", 1, "sum(1/n, n, 1, 10)"),
            ("x * .5", "5", 1, "x * .6"),
            ("x * 2.", "2", 1, "x * 3."),
        ] {
            assert_eq!(turn(text, at, notches).as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn what_is_not_a_number_is_left_alone() {
        for (text, at, notches) in [
            ("log2(x)", "2", 1),
            ("sin x", "x", 1),
            ("x + 3", "3", 0),
            ("1.2.3", "2", 1),
            ("x + 0.5", ".", 1),
        ] {
            assert_eq!(turn(text, at, notches), None, "{text} @ {at}");
        }
    }

    #[test]
    fn the_caret_keeps_its_place_in_the_line() {
        let line = "x + 9 + y";
        let nine = line.find('9').expect("a nine");
        let (moved, caret) = scrubbed(line, nine, 1, line.len()).expect("a number");
        assert_eq!(moved, "x + 10 + y");
        assert_eq!(
            caret,
            moved.len(),
            "after the number it moves along with it"
        );
        let (_, caret) = scrubbed(line, nine, 1, 2).expect("a number");
        assert_eq!(caret, 2, "before it, it stays");
    }
}
