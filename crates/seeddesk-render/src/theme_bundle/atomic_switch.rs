//! Switching themes on one vblank: commit_on_vblank compiles nothing (shaders are pre-compiled at
//! prepare time), drops the old theme only after full registration succeeds, and rolls back on
//! refusal. Each picture is registered twice under one ResourceId (resource texture and
//! NodeKind::Image) with identical pixels, so rollback restores both from the resource texture.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use seeddesk_scene::{ResourceId, ShaderId};

use super::loader::PreparedThemeBundle;
use super::WasmTrustContext;
use crate::engine::SceneRenderer;
use crate::pass3d::{PingPongFormat, RegisteredMaterialShader, ResourceTexture};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeSwitchReceipt {
    pub theme_name: String,
    pub generation: u64,
    pub vblank_seq: u64,
    pub materials_installed: usize,
    pub assets_installed: usize,
    pub has_sandbox: bool,
}

struct ActiveThemeBundle {
    bundle: PreparedThemeBundle,
    shader_ids: Vec<ShaderId>,
    /// Each registered as a resource texture and a raster image.
    resource_ids: Vec<ResourceId>,
}

enum Replaced<T> {
    Nothing,
    Was(T),
}

#[derive(Default)]
pub struct AtomicThemeSwitcher {
    active: Option<ActiveThemeBundle>,
    staged: Option<PreparedThemeBundle>,
    generation: u64,
    last_receipt: Option<ThemeSwitchReceipt>,
}

impl std::fmt::Debug for AtomicThemeSwitcher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AtomicThemeSwitcher")
            .field("active", &self.active_theme_name())
            .field(
                "staged",
                &self.staged.as_ref().map(|staged| &staged.theme.name),
            )
            .field("generation", &self.generation)
            .finish()
    }
}

impl AtomicThemeSwitcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stage(&mut self, prepared: PreparedThemeBundle) {
        self.staged = Some(prepared);
    }

    pub fn has_staged(&self) -> bool {
        self.staged.is_some()
    }

    pub fn active_theme_name(&self) -> Option<&str> {
        self.active
            .as_ref()
            .map(|active| active.bundle.theme.name.as_str())
    }

    pub fn active_generation(&self) -> u64 {
        self.generation
    }

    pub fn has_active_module(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.bundle.has_module())
    }

    pub fn last_receipt(&self) -> Option<&ThemeSwitchReceipt> {
        self.last_receipt.as_ref()
    }

    pub fn active_bundle(&self) -> Option<&PreparedThemeBundle> {
        self.active.as_ref().map(|active| &active.bundle)
    }

    /// Atomically installs the staged bundle at `vblank_seq` or rolls back completely on any shader
    /// or texture refusal, dropping the refused bundle; returns `Ok(None)` if nothing is staged.
    pub fn commit_on_vblank(
        &mut self,
        renderer: &mut SceneRenderer,
        vblank_seq: u64,
    ) -> Result<Option<ThemeSwitchReceipt>> {
        let Some(mut bundle) = self.staged.take() else {
            return Ok(None);
        };
        let theme_name = bundle.theme.name.clone();

        let mut shaders: Vec<(ShaderId, Replaced<RegisteredMaterialShader>)> = Vec::new();
        let mut textures: Vec<(ResourceId, Replaced<ResourceTexture>)> = Vec::new();
        let installed = install(renderer, &mut bundle, &mut shaders, &mut textures);
        if let Err(error) = installed {
            roll_back(renderer, shaders, textures);
            return Err(error).with_context(|| {
                format!("the theme {theme_name:?} could not go live, so the previous theme stays")
            });
        }

        let shader_ids: Vec<ShaderId> = shaders.iter().map(|(id, _)| *id).collect();
        let resource_ids: Vec<ResourceId> = textures.iter().map(|(id, _)| *id).collect();
        switch_simulations(
            renderer,
            self.active.as_ref().map(|old| &old.bundle),
            Some(&bundle),
        );
        if let Some(old) = self.active.take() {
            let kept_shaders: BTreeSet<ShaderId> = shader_ids.iter().copied().collect();
            let kept_textures: BTreeSet<ResourceId> = resource_ids.iter().copied().collect();
            for id in old.shader_ids {
                if !kept_shaders.contains(&id) {
                    renderer.unregister_material_shader(id);
                }
            }
            for id in old.resource_ids {
                if !kept_textures.contains(&id) {
                    unregister_picture(renderer, id);
                }
            }
        }

        self.generation = self.generation.wrapping_add(1);
        let receipt = ThemeSwitchReceipt {
            theme_name,
            generation: self.generation,
            vblank_seq,
            materials_installed: shader_ids.len(),
            assets_installed: resource_ids.len(),
            has_sandbox: bundle.has_module(),
        };
        self.active = Some(ActiveThemeBundle {
            bundle,
            shader_ids,
            resource_ids,
        });
        self.last_receipt = Some(receipt.clone());
        Ok(Some(receipt))
    }

    /// Revokes the active theme's WASM module under trust; caller must stop its running instances.
    pub fn demote_active(&mut self, trust: WasmTrustContext) -> bool {
        self.active.as_mut().is_some_and(|active| {
            let bundle = &mut active.bundle;
            let legacy = bundle.module.take();
            let world = bundle.world_module.take();
            std::mem::replace(&mut bundle.trust, trust) != trust
                || legacy.is_some()
                || world.is_some()
        })
    }

    /// Removes the active theme's shaders and pictures from `renderer`, for
    /// a switch to a theme that brings none; whatever was staged stays.
    pub fn clear_active(&mut self, renderer: &mut SceneRenderer) {
        let Some(old) = self.active.take() else {
            return;
        };
        switch_simulations(renderer, Some(&old.bundle), None);
        for id in old.shader_ids {
            renderer.unregister_material_shader(id);
        }
        for id in old.resource_ids {
            unregister_picture(renderer, id);
        }
        self.generation = self.generation.wrapping_add(1);
    }
}

fn install(
    renderer: &mut SceneRenderer,
    bundle: &mut PreparedThemeBundle,
    shaders: &mut Vec<(ShaderId, Replaced<RegisteredMaterialShader>)>,
    textures: &mut Vec<(ResourceId, Replaced<ResourceTexture>)>,
) -> Result<()> {
    for material in &bundle.materials {
        let before = renderer
            .material_shaders()
            .get(material.shader_id)
            .cloned()
            .map_or(Replaced::Nothing, Replaced::Was);
        renderer
            .register_verified_material_shader(material.shader_id, &material.verified)
            .with_context(|| format!("the material {:?} was refused", material.id))?;
        renderer.set_material_window_effect_role(
            material.shader_id,
            material.role == super::BundleMaterialRole::WindowEffect,
        );
        let is_living_bg = material.role == super::BundleMaterialRole::LivingBackground;
        let is_screen_post = material.role == super::BundleMaterialRole::ScreenPost;
        let clock_allowed = material.uses_clock
            || (is_living_bg && material.uses_rain)
            || material.role == super::BundleMaterialRole::PingPongSim;
        renderer.set_material_living_background_role(
            material.shader_id,
            is_living_bg,
            is_living_bg && !material.uses_clock && material.uses_rain,
        );
        renderer.set_material_screen_post_role(material.shader_id, is_screen_post);
        renderer.set_material_clock_allowed(material.shader_id, clock_allowed);
        renderer.set_material_kept_under_reduce_motion(
            material.shader_id,
            material.kept_under_reduce_motion,
        );
        shaders.push((material.shader_id, before));
    }
    for asset in &mut bundle.assets {
        // Pixels move into the renderer rather than being copied on the
        // drawing thread; the bundle keeps the asset's description.
        let Some((width, height, rgba)) = asset.decoded_rgba.take() else {
            continue;
        };
        let before = renderer
            .resource_textures()
            .get(asset.resource_id)
            .cloned()
            .map_or(Replaced::Nothing, Replaced::Was);
        // Recorded first: a refused raster image may already have dropped
        // what it replaced, which the rollback then restores.
        textures.push((asset.resource_id, before));
        renderer
            .register_raster_image(asset.resource_id, width, height, &rgba, false)
            .with_context(|| format!("the picture {:?} was refused", asset.id))?;
        renderer
            .register_resource_texture(asset.resource_id, width, height, rgba)
            .with_context(|| format!("the picture {:?} was refused", asset.id))?;
    }
    Ok(())
}

/// The simulations `bundle` declares, each with how it holds its state and its targets' scale.
fn simulations(
    bundle: &PreparedThemeBundle,
) -> impl Iterator<Item = (u64, PingPongFormat, f32)> + '_ {
    bundle.materials.iter().filter_map(|material| {
        let id = material
            .ping_pong_id
            .filter(|_| material.role == super::BundleMaterialRole::PingPongSim)?;
        Some((id, material.ping_pong_format, material.ping_pong_scale))
    })
}

/// Starts every simulation of the theme going and of the theme coming over from nothing, so no
/// state of one is ever shown in the other: the old theme's simulations go back to full-size
/// 8-bit targets and the new theme's take the format and scale it declares.
fn switch_simulations(
    renderer: &mut SceneRenderer,
    old: Option<&PreparedThemeBundle>,
    new: Option<&PreparedThemeBundle>,
) {
    for (id, _, _) in old.into_iter().flat_map(simulations) {
        renderer.set_ping_pong_format(id, PingPongFormat::Rgba8);
        renderer.set_ping_pong_scale(id, 1.0);
        renderer.reset_ping_pong(id);
    }
    for (id, format, scale) in new.into_iter().flat_map(simulations) {
        renderer.set_ping_pong_format(id, format);
        renderer.set_ping_pong_scale(id, scale);
        renderer.reset_ping_pong(id);
    }
}

fn unregister_picture(renderer: &mut SceneRenderer, id: ResourceId) {
    renderer.unregister_resource_texture(id);
    renderer.remove_image(id);
}

/// Undoes [`install`], newest first, so each id ends as it was.
fn roll_back(
    renderer: &mut SceneRenderer,
    shaders: Vec<(ShaderId, Replaced<RegisteredMaterialShader>)>,
    textures: Vec<(ResourceId, Replaced<ResourceTexture>)>,
) {
    for (id, before) in textures.into_iter().rev() {
        match before {
            Replaced::Nothing => unregister_picture(renderer, id),
            Replaced::Was(texture) => {
                // A picture is also drawn as an image; data never was.
                let image = if texture.format == PingPongFormat::Rgba8 {
                    let (width, height) = (texture.width, texture.height);
                    renderer.register_raster_image(id, width, height, &texture.rgba, false)
                } else {
                    renderer.remove_image(id);
                    Ok(())
                };
                let restored = image.and_then(|()| renderer.restore_resource_texture(id, texture));
                if let Err(error) = restored {
                    tracing::warn!(resource = id.0, %error, "could not restore a theme picture");
                }
            }
        }
    }
    for (id, before) in shaders.into_iter().rev() {
        match before {
            Replaced::Nothing => renderer.unregister_material_shader(id),
            Replaced::Was(shader) => {
                let restored = renderer
                    .register_verified_material_shader(id, &shader.verified())
                    .and_then(|()| {
                        renderer.set_material_window_effect_role(id, shader.is_window_effect);
                        renderer.set_material_living_background_role(
                            id,
                            shader.is_living_background,
                            shader.clock_requires_rain,
                        );
                        renderer.set_material_screen_post_role(id, shader.is_screen_post);
                        renderer.set_material_clock_allowed(id, shader.clock_allowed);
                        renderer.set_material_kept_under_reduce_motion(
                            id,
                            shader.kept_under_reduce_motion,
                        );
                        if shader.cpu_hook.is_some() {
                            renderer.set_material_shader_cpu_hook(id, shader.cpu_hook.clone())
                        } else {
                            Ok(())
                        }
                    });
                if let Err(error) = restored {
                    tracing::warn!(shader = id.0, %error, "could not restore a theme shader");
                }
            }
        }
    }
}
