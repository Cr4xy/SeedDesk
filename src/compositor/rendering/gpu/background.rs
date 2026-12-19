//! The desktop's background program (`GpuScene.background_program`, desktop
//! API 163): a generation-written GLSL function drawn opaque behind the
//! desktop's art and every window.
//!
//! Its time advances in whole steps of the declared length, and each display
//! keeps one quad under one identity whose damage grows only when a step
//! begins, its source or parameters change, or the display's grid does. A
//! frame that something else asks for therefore repaints the background only
//! where that something changed, and windows covering it hide its steps from
//! the damage tracker: a background nobody can see is not drawn.

use super::*;
use crate::desktop_protocol::BackgroundProgram;
use std::time::Duration;

/// The most background programs kept compiled at once: a theme's moving and
/// still forms, wet and dry, and the next theme's.
const KEPT_BACKGROUNDS: usize = 4;

const BACKGROUND_MAIN: &str = r#"
void main() {
    vec3 colour = clamp(seeddesk_background(v_coords), 0.0, 1.0);
    gl_FragColor = source_color(vec4(colour, 1.0)) * alpha;
}
"#;

const BACKGROUND_HEADER: &str = "precision highp float;\nuniform vec2 size;\nuniform float alpha;\nvarying vec2 v_coords;\nuniform float linear_scene;\nuniform float time_seconds;\nuniform vec2 output_size;\nuniform vec4 theme_parameters[4];\n";

impl GpuPrograms {
    /// Compiles the background program `scene` declares, before the scene is
    /// adopted: a source the renderer refuses refuses the whole declaration.
    pub(super) fn prepare_background(
        &mut self,
        renderer: &mut GlesRenderer,
        scene: &GpuScene,
        newly_declared: bool,
    ) -> Result<()> {
        let Some(background) = &scene.background_program else {
            return Ok(());
        };
        if self.backgrounds.contains_key(&background.source) {
            if newly_declared {
                program_kept();
            }
            return Ok(());
        }
        // Reuses `BOX_MAIN`'s `source_color` helper so colour-managed desktops decode background
        // colours into the linear scene identically to boxes.
        let colour = &BOX_MAIN[..BOX_MAIN
            .find("uniform vec2 region_origin;")
            .expect("the box shader declares its region after its colour helpers")];
        let colour = colour.replace("uniform float linear_scene;\n", "");
        let source = format!(
            "{BACKGROUND_HEADER}{colour}{}\n{BACKGROUND_MAIN}",
            background.source
        );
        let program = compiled(GpuProgramKind::LivingBackground, || {
            renderer.compile_custom_pixel_shader(
                source,
                &uniforms(&[
                    ("linear_scene", UniformType::_1f),
                    ("time_seconds", UniformType::_1f),
                    ("output_size", UniformType::_2f),
                    ("theme_parameters[0]", UniformType::_4f),
                    ("theme_parameters[1]", UniformType::_4f),
                    ("theme_parameters[2]", UniformType::_4f),
                    ("theme_parameters[3]", UniformType::_4f),
                ]),
            )
        })
        .context("prepare the background program")?;
        if self.backgrounds.len() >= KEPT_BACKGROUNDS {
            self.backgrounds.clear();
        }
        self.backgrounds.insert(background.source.clone(), program);
        Ok(())
    }
}

#[derive(Debug)]
pub(in crate::compositor) struct BackgroundLayer {
    id: Id,
    damage: DamageBag<i32, Physical>,
    drawn: Option<Drawn>,
}

#[derive(Debug, PartialEq)]
struct Drawn {
    source: String,
    parameters: [i32; crate::desktop_protocol::EFFECT_PARAMETER_COUNT],
    step: u64,
    grid: scene::OutputGrid,
    linear: bool,
}

impl Default for BackgroundLayer {
    fn default() -> Self {
        Self {
            id: Id::new(),
            damage: DamageBag::default(),
            drawn: None,
        }
    }
}

impl BackgroundLayer {
    pub(in crate::compositor) fn element(
        &mut self,
        programs: &GpuPrograms,
        grid: scene::OutputGrid,
        program: &BackgroundProgram,
        elapsed: Duration,
    ) -> Option<SeedDeskRenderElement> {
        let compiled = programs.backgrounds.get(&program.source)?.clone();
        let whole = full_rect(grid);
        let linear = managed::active();
        let now = Drawn {
            source: program.source.clone(),
            parameters: program.parameters,
            step: program.step_at(elapsed),
            grid,
            linear,
        };
        if self.drawn.as_ref() != Some(&now) {
            self.damage.add([whole]);
            self.drawn = Some(now);
        }
        let parameter = |slot: usize| program.parameters[slot] as f32 / 1024.0;
        let mut values = vec![
            Uniform::new("linear_scene", if linear { 1.0 } else { 0.0 }),
            Uniform::new("time_seconds", program.shown_seconds(elapsed)),
            Uniform::new(
                "output_size",
                [grid.device_width as f32, grid.device_height as f32],
            ),
        ];
        for (index, name) in [
            "theme_parameters[0]",
            "theme_parameters[1]",
            "theme_parameters[2]",
            "theme_parameters[3]",
        ]
        .into_iter()
        .enumerate()
        {
            values.push(Uniform::new(
                name,
                std::array::from_fn::<f32, 4, _>(|lane| parameter(index * 4 + lane)),
            ));
        }
        Some(SeedDeskRenderElement::Gpu(GpuRenderElement {
            id: self.id.clone(),
            rectangle: whole,
            program: GpuProgram::Box(compiled),
            pass: GpuPass::LivingBackground,
            uniforms: values,
            clip: Vec::new(),
            damage: Some(self.damage.snapshot()),
        }))
    }

    pub(in crate::compositor) fn owes_step(
        &self,
        program: &BackgroundProgram,
        elapsed: Duration,
    ) -> bool {
        program.moves()
            && self
                .drawn
                .as_ref()
                .is_some_and(|drawn| drawn.step != program.step_at(elapsed))
    }
}
