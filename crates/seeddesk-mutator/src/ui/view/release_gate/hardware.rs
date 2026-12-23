//! The page's Hardware evidence section as lines of text: what this computer's own displays, X11
//! programs and crash reports say about the newest build seen here.
//!
//! The section only tells. It offers no control, and the checks above it keep their colours
//! whatever it says. A build that is not canonical's newest commit is never drawn green.

use super::*;
use crate::hardware_evidence::{
    Absence, CrashEvidence, DisplayEvidence, FallbackCause, Freshness, ObservedBuild,
    ScreensEvidence, Verdict, XwaylandEvidence,
};
use seeddesk_core::performance::RendererTransport;
use std::time::Duration;

/// One line of the section, before it is placed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct EvidenceLine {
    pub(super) text: String,
    pub(super) tone: ReleaseGateTone,
    /// The line heads one of the three areas, in the colour of its verdict.
    pub(super) colour: Option<Colour>,
    /// The line heads the whole section.
    pub(super) heads_section: bool,
}

struct Lines {
    lines: Vec<EvidenceLine>,
    /// The letters one line holds.
    letters: usize,
}

impl Lines {
    fn push(&mut self, text: &str, tone: ReleaseGateTone) {
        for text in wrapped(text, self.letters) {
            self.lines.push(EvidenceLine {
                text,
                tone,
                colour: None,
                heads_section: false,
            });
        }
    }

    fn plain(&mut self, text: &str) {
        self.push(text, ReleaseGateTone::Plain);
    }

    fn quiet(&mut self, text: &str) {
        self.push(text, ReleaseGateTone::Subdued);
    }

    fn alert(&mut self, text: &str) {
        self.push(text, ReleaseGateTone::Attention);
    }

    /// The heading of one area, in its verdict's colour and words.
    fn area(&mut self, verdict: Verdict, newest: bool, [works, worked, none, problem]: [&str; 4]) {
        let (colour, key) = match verdict {
            Verdict::Proven if newest => (Colour::Green, works),
            Verdict::Proven => (Colour::Yellow, worked),
            Verdict::NoEvidence => (Colour::Grey, none),
            Verdict::Problem => (Colour::Red, problem),
        };
        self.lines.push(EvidenceLine {
            text: panel_format(key, &[]),
            tone: ReleaseGateTone::Heading,
            colour: Some(colour),
            heads_section: false,
        });
    }
}

/// `text` broken between words into lines of at most `letters`; a longer word keeps its own line.
fn wrapped(text: &str, letters: usize) -> Vec<String> {
    let mut lines = Vec::<String>::new();
    for word in text.split(' ') {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= letters => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

fn counted(key: &str, count: u64) -> String {
    panel_plural(key, count, &[("count", &count.to_string())])
}

/// `card1_hdmi_a_1` as the connector's own name, `HDMI-A-1`.
fn connector(output: &str) -> String {
    output
        .split_once('_')
        .filter(|(card, _)| card.starts_with("card"))
        .map_or(output, |(_, connector)| connector)
        .replace('_', "-")
        .to_ascii_uppercase()
}

fn graphics_card(driver: &str) -> &str {
    match driver {
        "nvidia-drm" | "nvidia" | "nouveau" => "NVIDIA",
        "amdgpu" | "radeon" => "AMD",
        "i915" | "xe" => "Intel",
        driver => driver,
    }
}

/// The section's lines, broken to fit `room`; without evidence it has not been read yet.
pub(super) fn evidence_lines(evidence: Option<&HardwareEvidence>, room: i32) -> Vec<EvidenceLine> {
    let mut lines = Lines {
        lines: vec![EvidenceLine {
            text: panel_text("release_gate.hardware.title").to_owned(),
            tone: ReleaseGateTone::Heading,
            colour: None,
            heads_section: true,
        }],
        // The room one letter takes, as the key beside the title counts it.
        letters: usize::try_from(room / metric(9).max(1)).unwrap_or(1).max(1),
    };
    lines.quiet(panel_text("release_gate.hardware.about"));
    match evidence {
        None => lines.quiet(panel_text("release_gate.hardware.reading")),
        Some(HardwareEvidence::Absent(absence)) => lines.plain(panel_text(match absence {
            Absence::NothingRecorded => "release_gate.hardware.nothing",
            Absence::Unreadable => "release_gate.hardware.unreadable",
            Absence::NoGraphicsCard => "release_gate.hardware.no_card",
        })),
        Some(HardwareEvidence::Observed(build)) => {
            build_lines(&mut lines, build);
            let newest = build.freshness == Freshness::Newest;
            screens_lines(&mut lines, &build.screens, newest);
            xwayland_lines(&mut lines, &build.xwayland, newest);
            crash_lines(&mut lines, &build.crashes, newest);
        }
    }
    lines.lines
}

fn build_lines(lines: &mut Lines, build: &ObservedBuild) {
    let when = release_gate_time(build.last_seen_unix_seconds.saturating_mul(1_000));
    let duration = crate::gate_elapsed_label(Duration::from_secs(build.recorded_seconds));
    let commit = short(&build.broker);
    if build.generation == build.broker {
        lines.plain(&panel_format(
            "release_gate.hardware.build",
            &[("commit", commit), ("when", &when), ("duration", &duration)],
        ));
    } else {
        lines.plain(&panel_format(
            "release_gate.hardware.build_and_desktop",
            &[
                ("commit", commit),
                ("desktop", short(&build.generation)),
                ("when", &when),
                ("duration", &duration),
            ],
        ));
    }
    for renderer in &build.renderers {
        if *renderer != build.generation {
            lines.alert(&panel_format(
                "release_gate.hardware.other_renderer",
                &[("commit", short(renderer))],
            ));
        }
    }
    match &build.freshness {
        Freshness::Newest => lines.quiet(panel_text("release_gate.hardware.newest")),
        Freshness::Another { changed } if changed.is_empty() => {
            lines.quiet(panel_text("release_gate.hardware.same_code"));
        }
        Freshness::Another { changed } => lines.alert(&counted(
            "release_gate.hardware.code_changed",
            changed.len() as u64,
        )),
        Freshness::Unknown => lines.alert(panel_text("release_gate.hardware.not_compared")),
    }
    if build.left_out > 0 {
        lines.quiet(&counted("release_gate.hardware.left_out", build.left_out));
    }
    if build.left_out_problem {
        lines.alert(panel_text("release_gate.hardware.left_out_problem"));
    }
}

fn screens_lines(lines: &mut Lines, screens: &ScreensEvidence, newest: bool) {
    lines.area(
        screens.verdict,
        newest,
        [
            "release_gate.hardware.screens.works",
            "release_gate.hardware.screens.worked",
            "release_gate.hardware.screens.none",
            "release_gate.hardware.screens.problem",
        ],
    );
    for (cause, count) in &screens.fallbacks {
        lines.alert(&counted(
            match cause {
                FallbackCause::WindowPicture => "release_gate.hardware.fallback.window",
                FallbackCause::Renderer => "release_gate.hardware.fallback.renderer",
                FallbackCause::Display => "release_gate.hardware.fallback.display",
                FallbackCause::DesktopPicture => "release_gate.hardware.fallback.desktop",
                FallbackCause::Unknown => "release_gate.hardware.fallback.unknown",
            },
            *count,
        ));
    }
    for display in &screens.displays {
        display_line(lines, display, screens.flips_recorded);
    }
    for graphics in &screens.graphics {
        lines.quiet(&panel_format(
            match graphics.transport {
                Some(RendererTransport::DmaBufSyncFile) => "release_gate.hardware.card.direct",
                Some(RendererTransport::MemfdShm) => "release_gate.hardware.card.copied",
                Some(RendererTransport::BrokerOnly) => "release_gate.hardware.card.no_renderer",
                None => "release_gate.hardware.card.unrecorded",
            },
            &[("card", graphics_card(&graphics.driver))],
        ));
    }
    let expected = screens.expected_fallbacks();
    if expected > 0 {
        lines.quiet(&counted(
            "release_gate.hardware.fallback.expected",
            expected,
        ));
    }
}

fn display_line(lines: &mut Lines, display: &DisplayEvidence, flips_recorded: bool) {
    let mut name = connector(&display.output);
    if display.refresh_mhz > 0 {
        let hertz = (f64::from(display.refresh_mhz) / 1_000.0).round();
        name = format!(
            "{name} · {} × {} · {hertz} Hz",
            display.width, display.height
        );
    }
    let (said, alert) = if display.missing_flips && display.flips == 0 {
        (
            counted("release_gate.hardware.screen.never", display.drawn),
            true,
        )
    } else if display.missing_flips {
        (
            counted("release_gate.hardware.screen.stopped", display.flips),
            true,
        )
    } else if display.flips > 0 {
        (
            counted("release_gate.hardware.screen.shown", display.flips),
            false,
        )
    } else if display.drawn > 0 && !flips_recorded {
        (
            counted("release_gate.hardware.screen.unrecorded", display.drawn),
            false,
        )
    } else {
        (
            panel_text("release_gate.hardware.screen.none").to_owned(),
            false,
        )
    };
    let text = format!("{name} · {said}");
    if alert {
        lines.alert(&text);
    } else {
        lines.plain(&text);
    }
}

fn xwayland_lines(lines: &mut Lines, xwayland: &XwaylandEvidence, newest: bool) {
    lines.area(
        xwayland.verdict,
        newest,
        [
            "release_gate.hardware.x11.works",
            "release_gate.hardware.x11.worked",
            "release_gate.hardware.x11.none",
            "release_gate.hardware.x11.problem",
        ],
    );
    match xwayland.verdict {
        Verdict::NoEvidence => lines.plain(panel_text("release_gate.hardware.x11.unused")),
        Verdict::Proven => lines.plain(&counted(
            "release_gate.hardware.x11.in_step",
            xwayland.explicit,
        )),
        Verdict::Problem => lines.alert(&counted(
            "release_gate.hardware.x11.out_of_step",
            xwayland.implicit,
        )),
    }
}

fn crash_lines(lines: &mut Lines, crashes: &CrashEvidence, newest: bool) {
    lines.area(
        crashes.verdict,
        newest,
        [
            "release_gate.hardware.crashes.works",
            "release_gate.hardware.crashes.worked",
            "release_gate.hardware.crashes.none",
            "release_gate.hardware.crashes.problem",
        ],
    );
    if crashes.broker > 0 {
        lines.alert(&counted(
            "release_gate.hardware.crashes.broker",
            crashes.broker,
        ));
    }
    if crashes.later_start {
        lines.alert(panel_text("release_gate.hardware.crashes.later_start"));
    }
    if crashes.renderer_failures > 0 {
        lines.alert(&counted(
            "release_gate.hardware.crashes.renderer",
            crashes.renderer_failures,
        ));
    }
    if !crashes.reports_read {
        lines.plain(panel_text("release_gate.hardware.crashes.unreadable"));
    }
}

/// A build seen working on two displays and without any X11 program, for the tests of the page.
#[cfg(test)]
pub(crate) fn observed_hardware(commit: &str, freshness: Freshness) -> ObservedBuild {
    use crate::hardware_evidence::GraphicsEvidence;
    let display = |output: &str, width, height, refresh_mhz, flips| DisplayEvidence {
        output: output.to_owned(),
        width,
        height,
        refresh_mhz,
        flips,
        drawn: flips,
        expected_fallbacks: 6,
        ..DisplayEvidence::default()
    };
    ObservedBuild {
        broker: commit.to_owned(),
        generation: commit.to_owned(),
        renderers: vec![commit.to_owned()],
        last_seen_unix_seconds: 1_765_740_000,
        recorded_seconds: 7_980,
        left_out: 2,
        left_out_problem: false,
        freshness,
        screens: ScreensEvidence {
            verdict: Verdict::Proven,
            graphics: vec![GraphicsEvidence {
                driver: "nvidia-drm".to_owned(),
                transport: Some(RendererTransport::DmaBufSyncFile),
            }],
            displays: vec![
                display("card1_dp_2", 3840, 2160, 144_000, 139_845),
                display("card1_hdmi_a_1", 1920, 1080, 59_940, 87_293),
            ],
            fallbacks: std::collections::BTreeMap::new(),
            flips_recorded: true,
        },
        xwayland: XwaylandEvidence::default(),
        crashes: CrashEvidence {
            verdict: Verdict::Proven,
            reports_read: true,
            ..CrashEvidence::default()
        },
    }
}
