//! The Keimling's hand-placed pixel sprites.
//!
//! Eyes, mouths and cheeks are drawn pixel by pixel for the creature's real
//! size rather than shrunk from a large drawing: shrunk eyes go to mush, and
//! the eyes are what carry its feelings. There are two sets, one designed
//! for the creature at one device pixel per logical pixel and one for one and
//! a half, and a display drawing it at another density stamps the set
//! nearer to it at a whole multiple, so every pixel stays a crisp square.
//!
//! `k` is the eye's ink, `w` its highlight, `c` the tinted lower light, `r`
//! the inside of a mouth, `p` its tongue.

pub(crate) struct Sprite {
    pub(crate) small: &'static [&'static str],
    pub(crate) large: &'static [&'static str],
}

pub(crate) const EYE_NEUTRAL: Sprite = Sprite {
    small: &[".kkk.", "kwwkk", "kwwkk", "kkkkk", "kkkck", ".kkk."],
    large: &[
        ".kkkkk.", "kwwkkkk", "kwwwkkk", "kwwkkkk", "kkkkkkk", "kkkkkkk", "kkkkcck", ".kkkkk.",
    ],
};

pub(crate) const EYE_BIG: Sprite = Sprite {
    small: &[
        ".kkkk.", "kwwkkk", "kwwkkk", "kkkkkk", "kkkkck", "kkkkkk", ".kkkk.",
    ],
    large: &[
        ".kkkkkk.", "kwwkkkkk", "kwwwkkkk", "kwwkkkkk", "kkkkkkkk", "kkkkkkkk", "kkkkkkkk",
        "kkkkkcck", ".kkkkkk.",
    ],
};

pub(crate) const EYE_SPARKLE: Sprite = Sprite {
    small: &[
        ".kkk.", "kwwkk", "kwwkk", "kkkkk", "kkkkk", "kkkwk", ".kkk.",
    ],
    large: &[
        ".kkkkk.", "kwwkkkk", "kwwwkkk", "kwwkkkk", "kkkkkkk", "kkkkkkk", "kkkkwwk", "kkkkwwk",
        ".kkkkk.",
    ],
};

pub(crate) const EYE_HAPPY: Sprite = Sprite {
    small: &[".kkk.", "kk.kk", "k...k"],
    large: &["..kkk..", ".kk.kk.", "kk...kk", "k.....k"],
};

pub(crate) const EYE_SLEEPY: Sprite = Sprite {
    small: &["kkkkk", "kwkkk", ".kkk."],
    large: &["kkkkkkk", "kkkkkkk", "kwwkkkk", "kkkkkkk", ".kkkkk."],
};

pub(crate) const EYE_CLOSED: Sprite = Sprite {
    small: &["k...k", ".kkk."],
    large: &["k.....k", "kk...kk", ".kkkkk."],
};

pub(crate) const EYE_SPIRAL: Sprite = Sprite {
    small: &[".kkk.", "k...k", "k.k.k", "k...k", ".kkk."],
    large: &[
        ".kkkkk.", "k.....k", "k.kkk.k", "k.k.k.k", "k.k.kkk", "k.k....", ".kkkkk.",
    ],
};

/// The left eye squeezed shut; the right one is its mirror image.
pub(crate) const EYE_WINCE: Sprite = Sprite {
    small: &["k....", ".kk..", "...kk", ".kk..", "k...."],
    large: &["kk.....", "..kk...", "....kkk", "..kk...", "kk....."],
};

/// The left eye under a lowered brow; the right one is its mirror image.
pub(crate) const EYE_DETERMINED: Sprite = Sprite {
    small: &["kk...", "kkkk.", "kwwkk", "kwkkk", ".kkk."],
    large: &[
        "kk.....", "kkkk...", "kkkkkk.", "kwwkkkk", "kwwkkkk", "kkkkkkk", ".kkkkk.",
    ],
};

pub(crate) const MOUTH_SMILE: Sprite = Sprite {
    small: &["k..k", ".kk."],
    large: &["k....k", ".kkkk."],
};

pub(crate) const MOUTH_OPEN: Sprite = Sprite {
    small: &["kkkk", "krrk", ".kk."],
    large: &["kkkkk", "krrrk", "krppk", ".kkk."],
};

pub(crate) const MOUTH_O: Sprite = Sprite {
    small: &[".kk.", "krrk", ".kk."],
    large: &[".kk.", "krrk", "krrk", ".kk."],
};

pub(crate) const MOUTH_YAWN: Sprite = Sprite {
    small: &[".k.", "krk", "krk", ".k."],
    large: &[".kk.", "krrk", "krrk", "krrk", ".kk."],
};

pub(crate) const MOUTH_WAVY: Sprite = Sprite {
    small: &[".k.k.", "k.k.k"],
    large: &[".k.k.k.", "k.k.k.k"],
};

pub(crate) const MOUTH_SLEEP: Sprite = Sprite {
    small: &["kk"],
    large: &["kkk"],
};

/// A mouth seen from the side, facing right.
pub(crate) const MOUTH_SIDE: Sprite = Sprite {
    small: &["k..", ".kk"],
    large: &["k...", ".kkk"],
};

pub(crate) const MOUTH_SIDE_OPEN: Sprite = Sprite {
    small: &["kk.", "krk", ".kk"],
    large: &["kkk.", "krrk", ".kkk"],
};

pub(crate) const CHEEK: Sprite = Sprite {
    small: &["pp"],
    large: &["ppp"],
};

/// The little marks around the creature, outlined so they read on any
/// background: `z` sleep letters, `s` a star, `y` and `W` a spark, `q` a
/// question mark.
pub(crate) const Z_SMALL: &[&str] = &["zzzz", "..z.", ".z..", "zzzz"];
pub(crate) const Z_MEDIUM: &[&str] = &["zzzzz", "...z.", "..z..", ".z...", "zzzzz"];
pub(crate) const Z_LARGE: &[&str] = &["zzzzzz", "....z.", "...z..", "..z...", ".z....", "zzzzzz"];
pub(crate) const STAR: &[&str] = &[".s.", "sss", ".s."];
pub(crate) const SPARK: &[&str] = &[".y.", "yWy", ".y."];
pub(crate) const QUESTION: &[&str] = &[".qq.", "q..q", "...q", "..q.", "....", "..q."];
pub(crate) const DOT: &[&str] = &["y"];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every sprite is a rectangle of known pixels, so a stamp lands exactly
    /// where its centre says.
    #[test]
    fn every_sprite_is_a_rectangle_of_known_pixels() {
        let faces = [
            &EYE_NEUTRAL,
            &EYE_BIG,
            &EYE_SPARKLE,
            &EYE_HAPPY,
            &EYE_SLEEPY,
            &EYE_CLOSED,
            &EYE_SPIRAL,
            &EYE_WINCE,
            &EYE_DETERMINED,
            &MOUTH_SMILE,
            &MOUTH_OPEN,
            &MOUTH_O,
            &MOUTH_YAWN,
            &MOUTH_WAVY,
            &MOUTH_SLEEP,
            &MOUTH_SIDE,
            &MOUTH_SIDE_OPEN,
            &CHEEK,
        ];
        let marks = [Z_SMALL, Z_MEDIUM, Z_LARGE, STAR, SPARK, QUESTION, DOT];
        for rows in faces
            .iter()
            .flat_map(|sprite| [sprite.small, sprite.large])
            .chain(marks)
        {
            let width = rows[0].len();
            assert!(rows.iter().all(|row| row.len() == width), "{rows:?}");
            assert!(rows
                .iter()
                .flat_map(|row| row.chars())
                .all(|pixel| ".kwcrpzsyWq".contains(pixel)));
        }
        assert_eq!(&EYE_NEUTRAL.small[1][1..3], "ww");
        assert_eq!(&EYE_NEUTRAL.small[2][1..3], "ww");
        assert_eq!(
            (EYE_NEUTRAL.small[0].len(), EYE_NEUTRAL.small.len()),
            (5, 6)
        );
        assert_eq!(
            (EYE_NEUTRAL.large[0].len(), EYE_NEUTRAL.large.len()),
            (7, 8)
        );
    }
}
