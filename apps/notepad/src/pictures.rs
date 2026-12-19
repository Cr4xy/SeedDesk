//! A read-only tab. The two sides share one transformation, including when
//! their pixel extents differ. Only the selected revision is decoded.
use crate::{
    app::Command,
    image_diff::{Analysis, Image, Pair, Revision, Source},
    image_gpu::{self, Frame, Mode, Renderer, Scene},
    inspect::WidgetSource,
    messages::{self, text},
    view::logical,
};
use seeddesk_app_drawing::{
    canvas::Canvas,
    geom::Rect,
    text::{Align, Text},
    widget_source,
};
use seeddesk_app_services::regional::{decimal, integer};
use seeddesk_app_storage::owned_work::{retire, Completion, OwnedWorkLane, WorkerReply};
use seeddesk_app_widgets::{
    slider::{Hold, Look, Range, Slider, SliderStyle, Steps},
    theme,
    zoom_pan::{self, Axes, Extent, Fit, Keep, Setup, ZoomPan},
};
use seeddesk_app_window::shell::{Key, PointerEventKind, BTN_LEFT};
use seeddesk_ui::{ButtonState, TextFieldModifiers};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

pub fn paths(value: &str) -> Result<[PathBuf; 2], &'static str> {
    seeddesk_app_ui::file_exchange::all_paths_in_uri_list(value.as_bytes())
        .and_then(|p| <[PathBuf; 2]>::try_from(p).ok())
        .filter(|paths| paths.iter().all(|path| path.is_absolute()))
        .ok_or("Choose two local pictures.")
}

struct Loaded {
    pair: Arc<Pair>,
    analysis: Analysis,
    cache: Arc<OnceLock<Option<Renderer>>>,
}

enum Reply {
    Index(Vec<Revision>),
    Loaded(Loaded),
    Analyzed(Analysis),
    Drawn(Box<Frame>),
}

fn zoom() -> ZoomPan {
    ZoomPan::new(
        Setup::new(Axes::Together, 1e-9, 128.)
            .from_the_middle()
            .actual_at(1.)
            .keeping(Keep::Inside),
    )
    .fitted(Fit::new().with_margin(8.).no_larger().following())
}

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub struct View {
    source: Source,
    history: Vec<Revision>,
    index: usize,
    data: Option<Loaded>,
    frame: Option<Frame>,
    error: Option<String>,
    lane: OwnedWorkLane<Result<Reply, String>>,
    mode: Mode,
    peek: Option<Mode>,
    zoom: ZoomPan,
    region: Option<usize>,
    tolerance: u8,
    opacity: u8,
    wipe: f64,
    background: usize,
    editor: Rect,
    scale: i32,
    pointer: Option<(f64, f64)>,
    handle: Option<Hold>,
    divider: bool,
}

impl Drop for View {
    fn drop(&mut self) {
        retire((self.data.take(), self.frame.take()));
    }
}

fn mode(command: Command) -> Option<Mode> {
    Some(match command {
        Command::SideBySide => Mode::Split,
        Command::Wipe => Mode::Wipe,
        Command::Blend => Mode::Blend,
        Command::Difference => Mode::Difference,
        _ => return None,
    })
}

impl View {
    pub fn new(source: Source, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let mut lane = OwnedWorkLane::default();
        lane.wake_with(wake);
        Self {
            source,
            history: Vec::new(),
            index: 0,
            data: None,
            frame: None,
            error: None,
            lane,
            mode: Mode::Split,
            peek: None,
            zoom: zoom(),
            region: None,
            tolerance: 0,
            opacity: 50,
            wipe: 0.5,
            background: 0,
            editor: Rect::EMPTY,
            scale: 1,
            pointer: None,
            handle: None,
            divider: false,
        }
    }

    pub fn busy(&self) -> bool {
        self.lane.work.is_busy()
    }

    // Coalesce motion while a worker is busy. Once its reply arrives, the
    // next measurement asks only for the latest view, never a backlog.
    pub fn prepare(&mut self, editor: Rect, scale: i32) {
        self.editor = editor;
        self.scale = scale.max(1);
        if self.busy() || self.error.is_some() {
            return;
        }
        let tolerance = self.tolerance;
        if let Some(data) = &self.data {
            let pair = data.pair.clone();
            if data.analysis.tolerance != tolerance {
                self.lane
                    .start(true, move || pair.analyze(tolerance).map(Reply::Analyzed));
            } else if let Some(scene) = self.scene() {
                if self.frame.as_ref().is_some_and(|f| f.scene == scene) {
                    return;
                }
                let cache = data.cache.clone();
                self.lane.start(true, move || {
                    image_gpu::render(pair, scene, &cache).map(|f| Reply::Drawn(Box::new(f)))
                });
            }
        } else {
            let source = self.source.clone();
            let revision = self.history.get(self.index).cloned();
            self.lane.start(true, move || {
                let Some(revision) = revision else {
                    return source.revisions().map(Reply::Index);
                };
                let pair = Arc::new(source.load(&revision)?);
                let analysis = pair.analyze(tolerance)?;
                Ok(Reply::Loaded(Loaded {
                    pair,
                    analysis,
                    cache: Arc::default(),
                }))
            });
        }
    }

    pub fn poll(&mut self) -> bool {
        let Some(received) = self.lane.work.try_receive() else {
            return false;
        };
        let reply = match received.reply {
            WorkerReply::Answer(answer) => answer,
            WorkerReply::Disconnected => Err(text("Image comparison failed.").into()),
        };
        self.lane
            .work
            .accept(
                &received.token,
                if reply.is_ok() {
                    Completion::Succeeded
                } else {
                    Completion::Failed
                },
            )
            .expect("our one outstanding job");
        match reply {
            Ok(Reply::Index(history)) => self.history = history,
            Ok(Reply::Loaded(data)) => {
                if data.pair.left.is_none() || data.pair.right.is_none() {
                    self.mode = Mode::Split;
                }
                self.data = Some(data);
            }
            Ok(Reply::Analyzed(analysis)) => {
                if let Some(data) = self.data.as_mut() {
                    data.analysis = analysis;
                }
            }
            Ok(Reply::Drawn(frame)) => self.frame = Some(*frame),
            Err(error) => self.error = Some(error),
        }
        true
    }

    pub fn toolbar(&self) -> Vec<Command> {
        use Command::*;
        let mut list = vec![
            SideBySide,
            Wipe,
            Blend,
            Difference,
            PreviousRegion,
            NextRegion,
            PictureBackground,
            FitPicture,
            ActualPixels,
        ];
        if self.history.len() > 1 {
            list.extend([PreviousDiffPart, NextDiffPart]);
        }
        list.push(Help);
        list
    }
    pub fn offers(&self, c: Command) -> bool {
        use Command::*;
        c.picture_only()
            || matches!(c, Help | CloseTab | NextTab | PreviousTab)
            || (matches!(c, PreviousDiffPart | NextDiffPart) && self.history.len() > 1)
    }
    pub fn enabled(&self, c: Command) -> bool {
        use Command::*;
        match c {
            PreviousDiffPart => self.index > 0 && !self.busy(),
            NextDiffPart => self.index + 1 < self.history.len() && !self.busy(),
            NextRegion | PreviousRegion => self.data.as_ref().is_some_and(|d| {
                d.analysis.tolerance == self.tolerance && !d.analysis.regions.is_empty()
            }),
            Help | CloseTab | NextTab | PreviousTab => true,
            _ => c.picture_only() && self.data.is_some(),
        }
    }
    pub fn checked(&self, c: Command) -> bool {
        mode(c) == Some(self.peek.unwrap_or(self.mode))
    }

    pub fn command(&mut self, c: Command) {
        self.cancel_hold();
        if let Some(mode) = mode(c) {
            self.mode = mode;
            return;
        }
        match c {
            Command::PreviousDiffPart | Command::NextDiffPart => {
                if c == Command::NextDiffPart {
                    self.index += 1;
                } else {
                    self.index -= 1;
                }
                retire((self.data.take(), self.frame.take()));
                self.error = None;
                self.region = None;
                self.zoom = zoom();
            }
            Command::FitPicture => self.zoom = zoom(),
            Command::ActualPixels => {
                if let Some(scene) = self.scene() {
                    self.zoom
                        .actual_size(&scene.first, scene.first.area.middle());
                }
            }
            Command::PictureBackground => self.background = (self.background + 1) % 3,
            Command::PreviousRegion | Command::NextRegion => {
                let (Some(data), Some(scene)) = (&self.data, self.scene()) else {
                    return;
                };
                let regions = &data.analysis.regions;
                if regions.is_empty() {
                    return;
                }
                let index = if c == Command::NextRegion {
                    self.region.map_or(0, |i| (i + 1) % regions.len())
                } else {
                    (self.region.unwrap_or(0) + regions.len() - 1) % regions.len()
                };
                self.region = Some(index);
                let r = regions[index];
                self.zoom.fit(
                    &scene.first,
                    Extent::new(r.x.into(), r.y.into(), r.width.into(), r.height.into()),
                    Fit::new().with_margin(f64::from(24 * self.scale)),
                );
            }
            _ => {}
        }
    }
    fn parts(&self) -> (Rect, Rect, Rect) {
        let (title, rest) = self.editor.split_top(30 * self.scale);
        let (image, controls) = rest.split_bottom(34 * self.scale);
        (title, image, controls)
    }

    fn scene(&self) -> Option<Scene> {
        let pair = &self.data.as_ref()?.pair;
        let (w, h) = pair.size();
        let content = Some(Extent::new(0., 0., w.into(), h.into()));
        let area = self.parts().1;
        if area.width < 2 || area.height < 1 {
            return None;
        }
        let mode = self.peek.unwrap_or(self.mode);
        let cut = if mode == Mode::Wipe {
            (self.wipe * f64::from(area.width)).round() as i32
        } else {
            area.width / 2
        };
        let (left, right) = if mode == Mode::Split {
            let (left, mut right) = area.split_left(cut);
            right.width = left.width;
            (left, right)
        } else {
            (area, area)
        };
        let background = match self.background {
            0 => [0xffbb_bbbb, 0xffee_eeee], // theme-ratchet: content
            1 => [0xff00_0000; 2],           // theme-ratchet: content
            _ => [0xffff_ffff; 2],           // theme-ratchet: content
        };
        Some(Scene {
            area,
            first: self.zoom.place(left, content),
            second: self.zoom.place(right, content),
            mode,
            cut,
            opacity: (u32::from(self.opacity) * 255 + 50) / 100,
            tolerance: self.tolerance,
            background,
            surround: theme::role_background(),
            scale: self.scale,
        })
    }

    pub fn revision_label(&self) -> Option<String> {
        let heading = &self.history.get(self.index)?.heading;
        (self.history.len() > 1).then(|| {
            format!(
                "{}/{}  ·  {}",
                self.index + 1,
                self.history.len(),
                seeddesk_ui::hidden_characters::on_one_line(heading)
            )
        })
    }

    pub fn zoom_label(&self) -> String {
        self.scene().map_or_else(String::new, |scene| {
            format!("{} %", decimal(scene.first.scale().0 * 100., 1))
        })
    }

    pub fn status(&self) -> String {
        if let Some(error) = &self.error {
            return format!("{} {error}", text("Image comparison failed."));
        }
        let Some(data) = &self.data else {
            return text("Loading pictures…").to_owned();
        };
        let a = &data.analysis;
        if a.tolerance != self.tolerance {
            return text("Comparing pictures…").to_owned();
        }
        if a.count == 0 && self.tolerance == 0 {
            return text(if data.pair.same_file {
                "Identical files"
            } else {
                "File changed, pixels identical"
            })
            .to_owned();
        }
        let regions = if let Some(index) = self.region {
            format!("{}/{}", integer(index + 1), integer(a.regions.len()))
        } else {
            integer(a.regions.len())
        };
        messages::format(
            "{count} of {total} pixels changed ({share} %) · Regions {regions}",
            &[
                ("count", &integer(a.count)),
                ("total", &integer(a.total)),
                ("share", &decimal(100. * a.count as f64 / a.total as f64, 3)),
                ("regions", &regions),
            ],
        )
    }
    pub fn slider_label(&self) -> String {
        if self.mode == Mode::Blend {
            format!("{} {} %", text("Opacity"), self.opacity)
        } else {
            format!("{} {}", text("Tolerance"), self.tolerance)
        }
    }
    fn controls(&self) -> (Rect, Rect, Rect) {
        let area = logical(self.parts().2, self.scale).inset_xy(8, 0);
        let (label, rest) = area.split_left(142.min(area.width / 3));
        let (slider, readout) = rest.split_left(180.min(area.width / 4));
        (label, slider, readout.inset_xy(8, 0))
    }
    pub fn slider_area(&self) -> Rect {
        let r = self.controls().1;
        let s = self.scale;
        Rect::new(r.x * s, r.y * s, r.width * s, r.height * s)
    }
    fn slider(&self) -> Slider {
        let (value, max) = if self.mode == Mode::Blend {
            (self.opacity, 100.)
        } else {
            (self.tolerance, 255.)
        };
        Slider::new(
            self.controls().1,
            Range::new(0., max).stepped(1.),
            value.into(),
            &SliderStyle::standard(),
        )
    }
    fn set_slider(&mut self, value: f64) {
        self.peek = None;
        if self.mode == Mode::Blend {
            self.opacity = value as u8;
        } else {
            self.tolerance = value as u8;
            self.region = None;
        }
    }
    fn probe(&self) -> Option<String> {
        let (x, y) = self.pointer?;
        let frame = self.frame.as_ref()?;
        if !frame.scene.area.holds(x, y) {
            return None;
        }
        let (x, y) = frame.scene.point(x as i32, y as i32);
        let pair = &self.data.as_ref()?.pair;
        let colour = |im: &Option<Image>| {
            im.as_ref()
                .and_then(|im| im.at(x, y))
                .map(|c| format!("#{:08X}", c.rotate_left(8)))
        };
        let a = colour(&pair.left);
        let b = colour(&pair.right);
        if a.is_none() && b.is_none() {
            return None;
        }
        Some(format!(
            "({x}, {y})   {} → {}",
            a.as_deref().unwrap_or("—"),
            b.as_deref().unwrap_or("—")
        ))
    }
    fn label(&self, i: usize, side: &Option<Image>) -> String {
        let caption = match &self.source {
            Source::Local(paths) => seeddesk_ui::hidden_characters::on_one_line(
                &paths[i].file_name().unwrap_or_default().to_string_lossy(),
            )
            .into_owned(),
            Source::Capture(_) => text(if i == 0 { "Before" } else { "After" }).to_owned(),
        };
        let Some(image) = side else {
            return text(if i == 0 { "Added" } else { "Removed" }).to_owned();
        };
        let (w, h) = image.size();
        let format = image.format.name();
        format!("{caption}  ·  {w} × {h}  {format}")
    }

    pub fn cancel_hold(&mut self) {
        self.peek = None;
        self.handle = None;
        self.divider = false;
        self.zoom.drop_hold();
    }
    pub fn release_space(&mut self) -> bool {
        if self.peek != Some(Mode::Before) {
            return false;
        }
        self.peek = Some(Mode::After);
        true
    }
    pub fn key(&mut self, key: &Key<'_>) -> bool {
        if key.keysym() == 32 && !key.modifiers.control && !key.modifiers.alt {
            self.peek = Some(Mode::Before);
            return true;
        }
        let press = key.press_as_command();
        if let Some(command) = zoom_pan::command(&press, true) {
            self.peek = None;
            if command == zoom_pan::Command::Fit {
                self.zoom = zoom();
                return true;
            }
            if let Some(scene) = self.scene() {
                return self
                    .zoom
                    .carry_out(&scene.first, command, scene.first.area.middle(), None);
            }
        }
        let slider = self.slider();
        if let Some(value) = press.named.and_then(|key| {
            slider.range().key(
                slider.value(),
                key,
                Steps {
                    fine: 1.,
                    coarse: 10.,
                },
            )
        }) {
            self.set_slider(value);
            return true;
        }
        false
    }
}

pub const HIT: WidgetSource = widget_source!(HitTest);
impl View {
    pub fn pointer(
        &mut self,
        x: f64,
        y: f64,
        kind: &PointerEventKind,
        modifiers: TextFieldModifiers,
    ) -> bool {
        let inside = self.editor.holds(x, y) && !matches!(kind, PointerEventKind::Leave { .. });
        self.pointer = inside.then_some((x, y));
        let held = self.handle.is_some() || self.divider || self.zoom.is_panning();
        if !inside && !held {
            return false;
        }
        let s = f64::from(self.scale);
        let press = matches!(
            kind,
            PointerEventKind::Press {
                button: BTN_LEFT,
                ..
            }
        );
        let release = matches!(
            kind,
            PointerEventKind::Release {
                button: BTN_LEFT,
                ..
            }
        );
        if matches!(
            kind,
            PointerEventKind::Press { .. } | PointerEventKind::Axis { .. }
        ) {
            self.peek = None;
        }
        if press {
            if let Some(hit) = self.slider().press(x / s, y / s) {
                self.handle = Some(hit.hold);
                if let Some(value) = hit.value {
                    self.set_slider(value);
                }
                return true;
            }
        }
        if let Some(handle) = self.handle {
            self.set_slider(handle.value(&self.slider(), x / s));
            if release {
                self.handle = None;
            }
            return true;
        }
        let Some(scene) = self.scene() else {
            return true;
        };
        if press
            && scene.mode == Mode::Wipe
            && (x - f64::from(scene.area.x + scene.cut)).abs() <= 9. * s
        {
            self.divider = true;
        }
        if self.divider {
            self.wipe = ((x - f64::from(scene.area.x)) / f64::from(scene.area.width)).clamp(0., 1.);
            if release {
                self.divider = false;
            }
            return true;
        }
        if scene.area.holds(x, y) || self.zoom.is_panning() {
            let view = if scene.second.area.holds(x, y) {
                &scene.second
            } else {
                &scene.first
            };
            if press {
                self.zoom.start_pan(view, BTN_LEFT, (x, y), 0.);
            } else {
                self.zoom.pointer_at(view, (x, y), kind, modifiers);
            }
        }
        true
    }
}

pub const DRAW: WidgetSource = widget_source!(Draw);
impl View {
    pub fn paint(&self, canvas: &mut Canvas, fonts: &Text) {
        let (title, area, controls) = self.parts();
        let scale = self.scale;
        canvas.fill(title, theme::role_chrome());
        canvas.fill(controls, theme::role_chrome());
        if let Some(frame) = self.frame.as_ref().filter(|f| f.scene.area == area) {
            let scene = frame.scene;
            for y in area.y..area.bottom() {
                if let Some((first, dest)) = canvas.device_row(y, area.x, area.right()) {
                    let offset = 4
                        * ((y - area.y) as usize * area.width as usize + (first - area.x) as usize);
                    dest.copy_from_slice(&frame.bytes[offset..offset + dest.len()]);
                }
            }
            if let Some(r) = self
                .region
                .and_then(|i| self.data.as_ref()?.analysis.regions.get(i))
            {
                for pane in [scene.first, scene.second] {
                    let (x, y) = pane.to_window((r.x.into(), r.y.into()));
                    let (u, v) = pane.to_window((r.right().into(), r.bottom().into()));
                    let bounds = Rect::new(
                        x.floor() as i32,
                        y.floor() as i32,
                        (u - x).ceil() as i32,
                        (v - y).ceil() as i32,
                    );
                    canvas.clipped(pane.area, |canvas| {
                        canvas.stroke(
                            bounds.inset_xy(-2 * scale, -2 * scale),
                            2 * scale,
                            theme::role_caret(),
                        )
                    });
                    if scene.mode != Mode::Split {
                        break;
                    }
                }
            }
            if matches!(scene.mode, Mode::Split | Mode::Wipe) {
                let edge = area.x + scene.cut;
                canvas.clipped(area, |canvas| {
                    canvas.fill(
                        Rect::new(edge - scale, area.y, 2 * scale, area.height),
                        theme::role_divider(),
                    );
                    if scene.mode == Mode::Wipe {
                        let grip = Rect::new(
                            edge - 5 * scale,
                            area.y + area.height / 2 - 18 * scale,
                            10 * scale,
                            36 * scale,
                        );
                        canvas.fill(grip, theme::role_chrome());
                        canvas.stroke(grip, scale, theme::role_text());
                    }
                });
            }
        }
        canvas.at_scale(scale, |canvas| {
            let draw = |canvas: &mut Canvas, r: Rect, words: &str| {
                fonts.draw_in(
                    canvas,
                    r,
                    Align::Left,
                    words,
                    theme::text_size(),
                    theme::role_text(),
                );
            };
            let Some(data) = self.data.as_ref() else {
                draw(canvas, logical(area, scale).inset_xy(12, 0), &self.status());
                return;
            };
            let band = logical(title, scale);
            let (left, right) = band.split_left(band.width / 2);
            draw(canvas, left.inset_xy(8, 0), &self.label(0, &data.pair.left));
            draw(
                canvas,
                right.inset_xy(8, 0),
                &self.label(1, &data.pair.right),
            );
            let (label, _, readout) = self.controls();
            draw(canvas, label, &self.slider_label());
            let hover = self
                .pointer
                .is_some_and(|(x, y)| self.slider_area().holds(x, y));
            self.slider().paint(
                canvas,
                Look::new(ButtonState::from_pointer(
                    true,
                    hover,
                    self.handle.is_some(),
                )),
                &SliderStyle::standard(),
            );
            let hint = self
                .probe()
                .filter(|_| self.peek.is_none())
                .unwrap_or_else(|| {
                    let background = text(["Checkerboard", "Black", "White"][self.background]);
                    let action = match self.peek.unwrap_or(self.mode) {
                        Mode::Before => text("Before"),
                        Mode::After => text("After"),
                        Mode::Difference => text("Pink changed · Green added · Orange removed"),
                        Mode::Wipe => text("Drag the divider"),
                        _ => text("Hold Space for before, release for after"),
                    };
                    format!("{action}  ·  {background}")
                });
            draw(canvas, readout, &hint);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        test_support::{open_viewer, run_window_command, ScratchStore},
        Notepad,
    };
    use seeddesk_app_window::shell::{test::TestWindow, Keysym};

    fn settle(window: &mut TestWindow<Notepad>) {
        window.turn();
        while window.app.picture().unwrap().busy() {
            window.with(|np, _| {
                assert!(np
                    .app
                    .picture_mut()
                    .unwrap()
                    .lane
                    .work
                    .wait_for_reply(std::time::Duration::from_secs(30)));
            });
            window.turn();
        }
        let view = window.app.picture().unwrap();
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.frame.is_some());
    }
    #[test]
    fn image_window_shares_zoom_scans_regions_and_reveals_each_side() {
        let dir = ScratchStore::new("picture-window");
        let pair = [dir.path("before.png"), dir.path("after.png")];
        let pixels = [8u8, 20, 80, 255].repeat(420 * 260);
        let mut changed = pixels.clone();
        changed[0] = 80;
        changed[4 * 419 + 3] = 254;
        for (path, rgba) in pair.iter().zip([pixels, changed]) {
            seeddesk_atomic_file::write(
                path,
                seeddesk_app_media::png::encode(420, 260, &rgba).unwrap(),
            )
            .unwrap();
        }
        let mut window = open_viewer(None);
        window
            .app
            .open_pictures("pictures".into(), String::new(), Source::Local(pair))
            .unwrap();
        settle(&mut window);
        assert!(!window.app.command_enabled(Command::Save));
        let view = window.app.picture().unwrap();
        assert_eq!(view.data.as_ref().unwrap().analysis.count, 2);
        let scene = view.scene().unwrap();
        let (x, y) = scene.first.to_window((0.5, 0.5));
        assert_eq!(window.frame().pixel(x as i32, y as i32), Some(0xff081450));
        window.move_to(x, y);
        assert_eq!(
            window.app.picture().unwrap().probe().unwrap(),
            "(0, 0)   #081450FF → #501450FF"
        );
        window.key(Keysym::F7);
        settle(&mut window);
        let view = window.app.picture().unwrap();
        assert_eq!(view.region, Some(0));
        let scene = view.scene().unwrap();
        assert!(scene.first.scale().0 > 1.);
        assert_eq!(scene.first.scale(), scene.second.scale());
        assert_eq!(scene.first.at(), scene.second.at());
        let (x, y) = scene.second.area.middle();
        window.drag((x, y), (x - 120., y - 65.), 3);
        settle(&mut window);
        let panned = window.app.picture().unwrap().scene().unwrap();
        assert_ne!(panned.first.at(), scene.first.at());
        assert_eq!(panned.first.at(), panned.second.at());
        assert!(run_window_command(&mut window, Command::NextRegion as u32));
        assert_eq!(window.app.picture().unwrap().region, Some(1));
        assert!(run_window_command(&mut window, Command::FitPicture as u32));
        assert!(run_window_command(&mut window, Command::Wipe as u32));
        settle(&mut window);
        let area = window.app.picture().unwrap().parts().1;
        let (x, y) = area.middle();
        window.drag((x, y), (x + 100., y), 4);
        settle(&mut window);
        assert!(window.app.picture().unwrap().wipe > 0.55);
        assert!(run_window_command(&mut window, Command::Blend as u32));
        window.key(Keysym::Right);
        assert_eq!(window.app.picture().unwrap().opacity, 51);
        window.key_down(Keysym::space);
        settle(&mut window);
        assert!(
            window
                .app
                .picture()
                .unwrap()
                .frame
                .as_ref()
                .unwrap()
                .scene
                .mode
                == Mode::Before
        );
        window.key_up(Keysym::space);
        settle(&mut window);
        assert!(
            window
                .app
                .picture()
                .unwrap()
                .frame
                .as_ref()
                .unwrap()
                .scene
                .mode
                == Mode::After
        );
        assert!(run_window_command(&mut window, Command::Difference as u32));
        assert!(run_window_command(
            &mut window,
            Command::PictureBackground as u32
        ));
        window.key(Keysym::Right);
        settle(&mut window);
        let view = window.app.picture().unwrap();
        assert_eq!(view.data.as_ref().unwrap().analysis.count, 1);
        let scene = view.scene().unwrap();
        let (x, y) = scene.first.to_window((0.5, 0.5));
        assert_eq!(window.frame().pixel(x as i32, y as i32), Some(0xffff3388));
        let (x, y) = view.slider_area().middle();
        window.drag((x, y), (x + 40., y), 3);
        settle(&mut window);
        let view = window.app.picture().unwrap();
        assert_eq!(view.data.as_ref().unwrap().analysis.count, 0);
        assert!(!window.app.command_enabled(Command::NextRegion));
        assert!(!view
            .status()
            .contains(text("File changed, pixels identical")));
    }

    #[test]
    fn image_identical_pixels_identify_metadata_only_changes() {
        let mut view = View::new(Source::Local(Default::default()), Arc::new(|| {}));
        for same_file in [true, false] {
            let pair = Arc::new(Pair {
                left: crate::image_diff::sample(1, &[6]),
                right: crate::image_diff::sample(1, &[6]),
                same_file,
            });
            view.data = Some(Loaded {
                analysis: pair.analyze(0).unwrap(),
                pair,
                cache: Arc::default(),
            });
            assert_eq!(
                view.status(),
                if same_file {
                    text("Identical files")
                } else {
                    text("File changed, pixels identical")
                }
            );
        }
    }
    #[test]
    fn image_command_takes_only_two_absolute_paths() {
        let args = "file:///a%20b.png\r\nfile:///c%23d.jpg\r\n";
        assert_eq!(
            paths(args).unwrap(),
            [PathBuf::from("/a b.png"), PathBuf::from("/c#d.jpg")]
        );
        assert!(paths("file:///a.png").is_err());
        assert!(paths(&args.repeat(2)).is_err());
    }
}
