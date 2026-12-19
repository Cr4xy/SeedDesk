//! Device-pixel drawing commands shared by the real window and pixel oracles.
//! Layout and glyph coverage stay identical to the software canvas.
use super::{Canvas, CanvasWork, Color, DeviceRect, Ink};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

#[derive(Clone, Debug)]
pub struct Quad {
    pub rect: DeviceRect,
    pub clip: DeviceRect,
    pub color: [f32; 4],
    pub radius: f32,
    pub image: Option<Arc<Image>>,
}

/// Device-pixel shape quad: corners (>0 rounds, <0 cuts), options[0] fill mode
/// (solid/linear/radial) with gradient endpoints or center+radius fractions, options[1] edge width,
/// and glow_geometry (offset, blur, spread). Colors are straight RGBA post-high-contrast.
#[derive(Clone, Debug)]
pub struct Shape {
    pub rect: DeviceRect,
    pub clip: DeviceRect,
    pub bounds: [f32; 4],
    pub corners: [f32; 4],
    pub fill: [[f32; 4]; 2],
    pub gradient: [f32; 4],
    pub options: [f32; 4],
    pub edge: [f32; 4],
    pub glow: [f32; 4],
    pub glow_geometry: [f32; 4],
}

#[derive(Clone, Debug)]
pub enum Command {
    Draw(Quad),
    Shape(Box<Shape>),
    Save(DeviceRect),
    Restore(u8),
}

#[derive(Default)]
pub struct Scene {
    pub commands: Vec<Command>,
    pub overflowed: bool,
    /// Recorded thinking indicators enabling in-place step updates via Scene::restep_thinking
    /// without re-walking the whole window.
    pub thinking: Vec<ThinkingMark>,
}

#[derive(Clone, Debug)]
pub struct ThinkingMark {
    pub commands: std::ops::Range<usize>,
    pub x: i32,
    pub y: i32,
    pub accent: Color,
    pub clip_top: i32,
    pub clip_bottom: i32,
    pub clip: Option<DeviceRect>,
    pub origin_y: i32,
    pub ink: Option<Ink>,
}

impl Scene {
    // An unexpectedly complex view must fall back instead of allocating an
    // unbounded command stream. Ordinary text uses one quad per glyph.
    const MAX_COMMANDS: usize = 262_144;

    /// Splices an updated thinking-indicator step in place, allowing command count to vary; returns
    /// false without mutating if indicator count != 1 or MAX_COMMANDS would be exceeded so caller
    /// redraws whole.
    pub fn restep_thinking(&mut self, width: i32, height: i32, scale: f32, step: u64) -> bool {
        let [mark] = self.thinking.as_slice() else {
            return false;
        };
        let mark = mark.clone();
        let mut fresh = Scene::default();
        {
            let mut canvas = Canvas::gpu(width, height, scale, &mut fresh);
            canvas.clip = mark.clip;
            canvas.origin_y = mark.origin_y;
            canvas.ink = mark.ink;
            super::draw_thinking_indicator(
                &mut canvas,
                mark.x,
                mark.y,
                mark.accent,
                step,
                mark.clip_top,
                mark.clip_bottom,
            );
        }
        let total = self.commands.len() - mark.commands.len() + fresh.commands.len();
        if fresh.overflowed
            || total > Self::MAX_COMMANDS
            || self.commands.get(mark.commands.clone()).is_none()
        {
            return false;
        }
        let start = mark.commands.start;
        let drawn = fresh.commands.len();
        self.commands.splice(mark.commands, fresh.commands);
        self.thinking[0].commands = start..start + drawn;
        true
    }

    pub fn push(&mut self, command: Command) {
        if self.commands.len() < Self::MAX_COMMANDS {
            self.commands.push(command);
        } else {
            self.overflowed = true;
        }
    }

    pub fn rect(
        &mut self,
        rect: DeviceRect,
        clip: DeviceRect,
        color: Color,
        alpha: u8,
        radius: f32,
        ink: Ink,
    ) {
        if rect.clamped(clip).is_empty() || alpha == 0 {
            return;
        }
        let color = color.presented(ink);
        let rgba = [
            color.0 as f32 / 255.0,
            color.1 as f32 / 255.0,
            color.2 as f32 / 255.0,
            alpha as f32 / 255.0,
        ];
        if radius == 0.0 {
            if let Some(Command::Draw(previous)) = self.commands.last_mut() {
                if previous.image.is_none()
                    && previous.radius == 0.0
                    && previous.clip == clip
                    && previous.color == rgba
                    && previous.rect.top == rect.top
                    && previous.rect.bottom == rect.bottom
                    && previous.rect.right == rect.left
                {
                    previous.rect.right = rect.right;
                    return;
                }
            }
        }
        self.push(Command::Draw(Quad {
            rect,
            clip,
            color: [
                color.0 as f32 / 255.0,
                color.1 as f32 / 255.0,
                color.2 as f32 / 255.0,
                alpha as f32 / 255.0,
            ],
            radius,
            image: None,
        }));
    }

    pub fn shape(&mut self, shape: Shape) {
        if shape.rect.clamped(shape.clip).is_empty() {
            return;
        }
        self.push(Command::Shape(Box::new(shape)));
    }

    pub fn image(&mut self, rect: DeviceRect, clip: DeviceRect, image: Arc<Image>, color: Color) {
        if rect.clamped(clip).is_empty() {
            return;
        }
        // A picture is drawn untinted, and white is white in high contrast
        // too; a glyph is tinted by its text's colour, which is moved.
        let color = color.presented(Ink::Text);
        self.push(Command::Draw(Quad {
            rect,
            clip,
            image: Some(image),
            radius: 0.0,
            color: [
                color.0 as f32 / 255.0,
                color.1 as f32 / 255.0,
                color.2 as f32 / 255.0,
                1.0,
            ],
        }));
    }
}

impl<'a> Canvas<'a> {
    pub fn gpu(width: i32, height: i32, scale: f32, scene: &'a mut Scene) -> Self {
        Self {
            pixels: &mut [],
            device_width: width,
            device_height: height,
            scale,
            work: CanvasWork::Gpu(scene),
            ink: None,
            clip: None,
            origin_y: 0,
            trusted_mask: None,
        }
    }

    pub fn gpu_commands(&self) -> Option<usize> {
        match &self.work {
            CanvasWork::Gpu(scene) => Some(scene.commands.len()),
            _ => None,
        }
    }

    pub fn mark_thinking(&mut self, started: Option<usize>, mut mark: ThinkingMark) {
        let (Some(started), CanvasWork::Gpu(scene)) = (started, &mut self.work) else {
            return;
        };
        mark.commands = started..scene.commands.len();
        scene.thinking.push(mark);
    }

    pub fn gpu_rect(
        &mut self,
        rect: DeviceRect,
        clip: DeviceRect,
        color: Color,
        alpha: u8,
        radius: f32,
    ) -> bool {
        let clip = self.output_rect(clip.clamped(self.bounds()));
        let rect = self.output_rect(rect);
        let ink = self.ink_of(rect);
        if let CanvasWork::Gpu(scene) = &mut self.work {
            scene.rect(rect, clip, color, alpha, radius, ink);
            true
        } else {
            false
        }
    }

    pub fn gpu_image(
        &mut self,
        rect: DeviceRect,
        clip: DeviceRect,
        image: Arc<Image>,
        color: Color,
    ) -> bool {
        let clip = self.output_rect(clip.clamped(self.bounds()));
        let rect = self.output_rect(rect);
        if let CanvasWork::Gpu(scene) = &mut self.work {
            scene.image(rect, clip, image, color);
            true
        } else {
            false
        }
    }
}
