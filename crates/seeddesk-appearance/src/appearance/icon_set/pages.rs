//! Monochrome marks for Settings pages when a theme disables `icons.page_pictures`.
//! Drawn in the theme's text colour with uniform line weight inside the unit square, padded clear
//! of its edges.

use super::sketch::{Picture, Sketch};
use std::f64::consts::{FRAC_PI_2, PI};

/// How wide a page mark's lines are, as a share of its square.
const LINE: f64 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Appearance,
    Fun,
    Accessibility,
    Language,
    Time,
    Account,
    Clipboard,
    Keyboard,
    Mouse,
    TouchpadGestures,
    Tablet,
    Sound,
    Camera,
    Printers,
    Graphics,
    Network,
    Bluetooth,
    ScreenSharing,
    Startup,
    WindowRules,
    DefaultApplications,
    Dictation,
    Keyrings,
    Fingerprints,
    SecurityKeys,
    Firmware,
    AssetRepositories,
    Installations,
    OwnFiles,
}

impl Page {
    /// Every page, in the order Settings lists them.
    pub const ALL: [Self; 29] = [
        Self::Appearance,
        Self::Fun,
        Self::Accessibility,
        Self::Language,
        Self::Time,
        Self::Account,
        Self::Clipboard,
        Self::Keyboard,
        Self::Mouse,
        Self::TouchpadGestures,
        Self::Tablet,
        Self::Sound,
        Self::Camera,
        Self::Printers,
        Self::Graphics,
        Self::Network,
        Self::Bluetooth,
        Self::ScreenSharing,
        Self::Startup,
        Self::WindowRules,
        Self::DefaultApplications,
        Self::Dictation,
        Self::Keyrings,
        Self::Fingerprints,
        Self::SecurityKeys,
        Self::Firmware,
        Self::AssetRepositories,
        Self::Installations,
        Self::OwnFiles,
    ];
}

impl Picture for Page {
    fn sketch(&self, s: &mut Sketch) {
        match self {
            Self::Appearance => {
                s.ring((0.5, 0.5), 0.34, LINE);
                s.fill(&half_disc((0.5, 0.5), 0.34));
            }
            Self::Accessibility => {
                s.ring((0.5, 0.5), 0.38, LINE);
                s.disc((0.5, 0.29), 0.065);
                s.stroke(&[(0.29, 0.41), (0.5, 0.45), (0.71, 0.41)], LINE);
                s.stroke(&[(0.5, 0.45), (0.5, 0.6)], LINE);
                s.stroke(&[(0.38, 0.77), (0.5, 0.6), (0.62, 0.77)], LINE);
            }
            Self::Language => {
                s.ring((0.5, 0.5), 0.36, LINE);
                s.ellipse((0.5, 0.5), (0.15, 0.36), LINE);
                s.stroke(&[(0.14, 0.5), (0.86, 0.5)], LINE);
                s.elliptic_arc((0.5, 0.17), (0.3, 0.14), 0.25 * PI, 0.75 * PI, LINE * 0.8);
                s.elliptic_arc((0.5, 0.83), (0.3, 0.14), 1.25 * PI, 1.75 * PI, LINE * 0.8);
            }
            Self::Time => {
                s.ring((0.5, 0.5), 0.36, LINE);
                s.stroke(&[(0.5, 0.5), (0.5, 0.27)], LINE);
                s.stroke(&[(0.5, 0.5), (0.66, 0.58)], LINE);
            }
            Self::Keyboard => {
                s.frame((0.12, 0.28), (0.88, 0.72), LINE);
                for x in [0.26, 0.4, 0.54, 0.68] {
                    s.stroke(&[(x, 0.41)], LINE * 1.2);
                }
                for x in [0.33, 0.47, 0.61] {
                    s.stroke(&[(x, 0.5)], LINE * 1.2);
                }
                s.stroke(&[(0.34, 0.6), (0.66, 0.6)], LINE);
            }
            Self::Mouse => {
                s.ellipse((0.5, 0.52), (0.22, 0.33), LINE);
                s.stroke(&[(0.29, 0.43), (0.71, 0.43)], LINE * 0.8);
                s.stroke(&[(0.5, 0.2), (0.5, 0.43)], LINE * 0.8);
                s.stroke(&[(0.5, 0.29), (0.5, 0.35)], LINE * 1.3);
            }
            Self::Fun => {
                s.disc((0.5, 0.17), 0.06);
                s.fill(&[
                    (0.5, 0.17),
                    (0.284, 0.576),
                    (0.428, 0.54),
                    (0.414, 0.736),
                    (0.481, 0.738),
                    (0.49, 0.55),
                    (0.614, 0.616),
                ]);
                s.arc((0.5, 0.17), 0.64, 0.3 * PI, 0.7 * PI, LINE * 0.8);
            }
            Self::Sound => {
                s.fill(&[
                    (0.14, 0.4),
                    (0.29, 0.4),
                    (0.48, 0.22),
                    (0.48, 0.78),
                    (0.29, 0.6),
                    (0.14, 0.6),
                ]);
                s.arc((0.5, 0.5), 0.16, -0.3 * PI, 0.3 * PI, LINE);
                s.arc((0.5, 0.5), 0.3, -0.3 * PI, 0.3 * PI, LINE);
            }
            Self::Camera => {
                s.frame((0.12, 0.34), (0.88, 0.8), LINE);
                s.ring((0.5, 0.57), 0.14, LINE);
                s.stroke(
                    &[(0.32, 0.34), (0.38, 0.22), (0.62, 0.22), (0.68, 0.34)],
                    LINE,
                );
            }
            Self::Printers => {
                s.stroke(
                    &[(0.28, 0.38), (0.28, 0.14), (0.72, 0.14), (0.72, 0.38)],
                    LINE,
                );
                s.stroke(
                    &[
                        (0.28, 0.7),
                        (0.14, 0.7),
                        (0.14, 0.38),
                        (0.86, 0.38),
                        (0.86, 0.7),
                        (0.72, 0.7),
                    ],
                    LINE,
                );
                s.frame((0.28, 0.58), (0.72, 0.86), LINE);
            }
            // Three machines on one link, as the bar's network mark draws it.
            Self::Network => {
                s.block((0.38, 0.12), (0.62, 0.28), 0.03);
                s.block((0.12, 0.72), (0.36, 0.88), 0.03);
                s.block((0.64, 0.72), (0.88, 0.88), 0.03);
                s.stroke(&[(0.5, 0.28), (0.5, 0.5)], LINE);
                s.stroke(
                    &[(0.24, 0.72), (0.24, 0.5), (0.76, 0.5), (0.76, 0.72)],
                    LINE,
                );
            }
            Self::Bluetooth => {
                s.stroke(
                    &[
                        (0.3, 0.3),
                        (0.7, 0.68),
                        (0.5, 0.86),
                        (0.5, 0.14),
                        (0.7, 0.32),
                        (0.3, 0.7),
                    ],
                    LINE,
                );
            }
            Self::Account => {
                s.ring((0.5, 0.36), 0.16, LINE);
                s.stroke(
                    &[
                        (0.18, 0.86),
                        (0.24, 0.7),
                        (0.36, 0.6),
                        (0.5, 0.57),
                        (0.64, 0.6),
                        (0.76, 0.7),
                        (0.82, 0.86),
                    ],
                    LINE,
                );
            }
            Self::Startup => {
                s.ring((0.5, 0.5), 0.36, LINE);
                s.fill(&[(0.42, 0.33), (0.68, 0.5), (0.42, 0.67)]);
            }
            Self::Clipboard => {
                s.stroke(
                    &[
                        (0.36, 0.2),
                        (0.22, 0.2),
                        (0.22, 0.88),
                        (0.78, 0.88),
                        (0.78, 0.2),
                        (0.64, 0.2),
                    ],
                    LINE,
                );
                s.block((0.36, 0.12), (0.64, 0.28), 0.04);
                s.stroke(&[(0.34, 0.46), (0.66, 0.46)], LINE);
                s.stroke(&[(0.34, 0.6), (0.66, 0.6)], LINE);
                s.stroke(&[(0.34, 0.74), (0.54, 0.74)], LINE);
            }
            Self::TouchpadGestures => {
                s.frame((0.12, 0.2), (0.88, 0.8), LINE);
                s.disc((0.56, 0.4), 0.07);
                s.disc((0.56, 0.6), 0.07);
                s.stroke(&[(0.27, 0.4), (0.41, 0.4)], LINE * 0.6);
                s.stroke(&[(0.27, 0.6), (0.41, 0.6)], LINE * 0.6);
                s.head((0.8, 0.5), (1.0, 0.0), 0.11, 0.18);
            }
            Self::Tablet => {
                s.stroke(
                    &[
                        (0.78, 0.14),
                        (0.86, 0.22),
                        (0.42, 0.66),
                        (0.34, 0.58),
                        (0.78, 0.14),
                    ],
                    LINE,
                );
                s.fill(&[(0.34, 0.58), (0.42, 0.66), (0.24, 0.76)]);
                s.curve((0.14, 0.88), (0.3, 0.8), (0.5, 0.94), (0.86, 0.86), LINE);
            }
            Self::Graphics => {
                s.stroke(&[(0.12, 0.2), (0.12, 0.82)], LINE);
                s.frame((0.12, 0.3), (0.88, 0.66), LINE * 0.8);
                s.ring((0.37, 0.48), 0.09, LINE * 0.7);
                s.ring((0.63, 0.48), 0.09, LINE * 0.7);
                s.stroke(&[(0.34, 0.82), (0.72, 0.82)], LINE);
            }
            Self::ScreenSharing => {
                s.frame((0.12, 0.18), (0.88, 0.68), LINE);
                s.stroke(&[(0.5, 0.68), (0.5, 0.84)], LINE);
                s.stroke(&[(0.32, 0.84), (0.68, 0.84)], LINE);
                s.stroke(&[(0.36, 0.54), (0.56, 0.36)], LINE);
                s.head((0.66, 0.28), (1.0, -0.85), 0.16, 0.2);
            }
            Self::WindowRules => {
                s.frame((0.14, 0.14), (0.86, 0.6), LINE * 0.8);
                s.stroke(&[(0.14, 0.29), (0.86, 0.29)], LINE * 0.8);
                s.stroke(&[(0.14, 0.84), (0.86, 0.84)], LINE * 0.7);
                for (x, height) in [
                    (0.14, 0.12),
                    (0.32, 0.06),
                    (0.5, 0.12),
                    (0.68, 0.06),
                    (0.86, 0.12),
                ] {
                    s.stroke(&[(x, 0.84), (x, 0.84 - height)], LINE * 0.6);
                }
            }
            Self::DefaultApplications => {
                s.block((0.14, 0.14), (0.42, 0.42), 0.06);
                s.block((0.58, 0.14), (0.86, 0.42), 0.06);
                s.block((0.14, 0.58), (0.42, 0.86), 0.06);
                s.stroke(&[(0.56, 0.72), (0.66, 0.82), (0.86, 0.6)], LINE);
            }
            Self::Dictation => {
                s.block((0.4, 0.12), (0.6, 0.56), 0.1);
                s.arc((0.5, 0.44), 0.22, 0.0, PI, LINE);
                s.stroke(&[(0.5, 0.66), (0.5, 0.84)], LINE);
                s.stroke(&[(0.34, 0.86), (0.66, 0.86)], LINE);
            }
            Self::Keyrings => {
                s.ring((0.3, 0.5), 0.15, LINE);
                s.stroke(&[(0.45, 0.5), (0.86, 0.5)], LINE);
                s.stroke(&[(0.72, 0.5), (0.72, 0.64)], LINE);
                s.stroke(&[(0.84, 0.5), (0.84, 0.6)], LINE);
            }
            // Uses finer lines (`LINE * 0.6`) than other marks so four concentric ridges stay
            // distinct.
            Self::Fingerprints => {
                s.elliptic_arc((0.5, 0.56), (0.07, 0.1), 0.95 * PI, 2.05 * PI, LINE * 0.6);
                s.elliptic_arc((0.5, 0.58), (0.15, 0.2), 0.8 * PI, 2.15 * PI, LINE * 0.6);
                s.elliptic_arc((0.5, 0.6), (0.23, 0.3), 0.7 * PI, 2.1 * PI, LINE * 0.6);
                s.elliptic_arc((0.5, 0.62), (0.31, 0.4), 0.85 * PI, 2.2 * PI, LINE * 0.6);
                s.stroke(&[(0.57, 0.575), (0.57, 0.72)], LINE * 0.6);
            }
            Self::SecurityKeys => {
                s.stroke(&[(0.4, 0.34), (0.4, 0.12), (0.6, 0.12), (0.6, 0.34)], LINE);
                s.frame((0.28, 0.34), (0.72, 0.88), LINE);
                s.ring((0.5, 0.6), 0.11, LINE);
                s.disc((0.5, 0.6), 0.04);
            }
            Self::Firmware => {
                s.frame((0.26, 0.26), (0.74, 0.74), LINE);
                for along in [0.38, 0.5, 0.62] {
                    s.stroke(&[(along, 0.12), (along, 0.26)], LINE * 0.7);
                    s.stroke(&[(along, 0.74), (along, 0.88)], LINE * 0.7);
                    s.stroke(&[(0.12, along), (0.26, along)], LINE * 0.7);
                    s.stroke(&[(0.74, along), (0.88, along)], LINE * 0.7);
                }
                s.stroke(&[(0.5, 0.62), (0.5, 0.48)], LINE * 0.8);
                s.head((0.5, 0.36), (0.0, -1.0), 0.14, 0.2);
            }
            Self::Installations => {
                s.fill(&[(0.5, 0.14), (0.88, 0.34), (0.5, 0.54), (0.12, 0.34)]);
                s.stroke(&[(0.12, 0.52), (0.5, 0.72), (0.88, 0.52)], LINE);
                s.stroke(&[(0.12, 0.68), (0.5, 0.88), (0.88, 0.68)], LINE);
            }
            Self::AssetRepositories => {
                s.stroke(
                    &[(0.14, 0.48), (0.14, 0.86), (0.86, 0.86), (0.86, 0.48)],
                    LINE,
                );
                s.stroke(&[(0.14, 0.48), (0.36, 0.48)], LINE);
                s.stroke(&[(0.64, 0.48), (0.86, 0.48)], LINE);
                s.stroke(&[(0.5, 0.12), (0.5, 0.52)], LINE);
                s.head((0.5, 0.7), (0.0, 1.0), 0.2, 0.26);
            }
            // A folder with a small lock mark inside it: SeedDesk's own folders.
            Self::OwnFiles => {
                s.stroke(
                    &[
                        (0.14, 0.24),
                        (0.4, 0.24),
                        (0.48, 0.34),
                        (0.86, 0.34),
                        (0.86, 0.82),
                        (0.14, 0.82),
                        (0.14, 0.24),
                    ],
                    LINE,
                );
                s.ring((0.5, 0.54), 0.08, LINE * 0.75);
                s.stroke(&[(0.5, 0.62), (0.5, 0.71)], LINE * 0.75);
            }
        }
    }
}

/// The left half of a disc as the corners of a filled outline: the arc from
/// its foot round to its top, closed by the diameter between them.
fn half_disc(centre: (f64, f64), radius: f64) -> Vec<(f64, f64)> {
    const PIECES: usize = 24;
    (0..=PIECES)
        .map(|piece| {
            let angle = FRAC_PI_2 + PI * piece as f64 / PIECES as f64;
            (
                centre.0 + radius * angle.cos(),
                centre.1 + radius * angle.sin(),
            )
        })
        .collect()
}
