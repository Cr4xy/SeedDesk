//! The raw `seeddesk_theme_v1` imports.
//!
//! One list declares every import with its exact name, arguments and answer.
//! From it come the WebAssembly import block, the native functions of the same
//! names, and [`IMPORTS`], the signatures as WebAssembly sees them. A module
//! links only the imports it calls, so one that never uses the world's calls
//! never asks for them.
//!
//! Pointers are declared as pointers: on `wasm32` they are the `u32` offsets
//! the host reads.

/// A WebAssembly value type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueType {
    I32,
    I64,
    F32,
    F64,
}

/// One import as WebAssembly sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportSignature {
    pub name: &'static str,
    pub params: &'static [ValueType],
    pub result: Option<ValueType>,
}

trait Param {
    const TYPE: ValueType;
}

trait Answer {
    const TYPE: Option<ValueType>;
}

macro_rules! value_types {
    ($($type:ty => $value:ident),* $(,)?) => {
        $(
            impl Param for $type {
                const TYPE: ValueType = ValueType::$value;
            }
            impl Answer for $type {
                const TYPE: Option<ValueType> = Some(ValueType::$value);
            }
        )*
    };
}

value_types!(i32 => I32, u32 => I32, i64 => I64, f32 => F32, f64 => F64);

impl<T> Param for *const T {
    const TYPE: ValueType = ValueType::I32;
}

impl<T> Param for *mut T {
    const TYPE: ValueType = ValueType::I32;
}

impl Answer for () {
    const TYPE: Option<ValueType> = None;
}

/// Declares each import, and after `else` what it answers natively while no
/// mock host runs an export: what the sandbox answers between calls.
macro_rules! host_imports {
    ($(fn $name:ident($($arg:ident: $type:ty),* $(,)?) -> $answer:ty, else $idle:expr;)*) => {
        #[cfg(target_arch = "wasm32")]
        #[link(wasm_import_module = "seeddesk_theme_v1")]
        extern "C" {
            $(pub fn $name($($arg: $type),*) -> $answer;)*
        }

        $(
            /// # Safety
            ///
            /// Every pointer must be valid for the length passed with it, or
            /// for the size the interface fixes.
            #[cfg(not(target_arch = "wasm32"))]
            #[allow(clippy::too_many_arguments, clippy::unused_unit)]
            pub unsafe fn $name($($arg: $type),*) -> $answer {
                #[cfg(feature = "mock-host")]
                // SAFETY: the caller's promise is passed on unchanged.
                #[allow(unused_unsafe)]
                if let Some(answer) =
                    crate::mock::with_running(|host| unsafe { host.$name($($arg),*) })
                {
                    return answer;
                }
                $(let _ = $arg;)*
                $idle
            }
        )*

        /// Every import this SDK declares.
        pub const IMPORTS: &[ImportSignature] = &[
            $(ImportSignature {
                name: stringify!($name),
                params: &[$(<$type as Param>::TYPE),*],
                result: <$answer as Answer>::TYPE,
            }),*
        ];
    };
}

host_imports! {
    // Every module: the frame.
    fn host_time_ms() -> f64, else 0.0;
    fn host_dt_ms() -> f32, else 0.0;
    fn host_frame_seq() -> i64, else 0;
    fn host_pointer_x() -> f32, else 0.0;
    fn host_pointer_y() -> f32, else 0.0;
    fn host_pointer_vx() -> f32, else 0.0;
    fn host_pointer_vy() -> f32, else 0.0;
    fn host_viewport_w() -> f32, else 0.0;
    fn host_viewport_h() -> f32, else 0.0;
    fn host_scale_factor() -> f32, else 1.0;
    fn host_reduce_motion() -> i32, else 0;
    fn host_high_contrast() -> i32, else 0;
    fn host_screen_effects_off() -> i32, else 0;

    // Every module: emitters answering the new node, or 0 when refused.
    fn emit_group(tx: f32, ty: f32, tz: f32, opacity: f32, layer: i32) -> i64, else 0;
    fn emit_sdf_box(
        parent_id: i64, x: f32, y: f32, w: f32, h: f32, radius: f32,
        r: f32, g: f32, b: f32, a: f32, layer: i32,
    ) -> i64, else 0;
    fn emit_image_asset(
        parent_id: i64, resource_id: i64, x: f32, y: f32, w: f32, h: f32,
        r: f32, g: f32, b: f32, a: f32, layer: i32,
    ) -> i64, else 0;
    fn emit_material_pass(
        parent_id: i64, shader_id: i64, x: f32, y: f32, w: f32, h: f32,
        u0: f32, u1: f32, u2: f32, u3: f32, ping_pong_id: i64, layer: i32,
    ) -> i64, else 0;
    fn emit_mesh3d_quad(
        parent_id: i64, x: f32, y: f32, w: f32, h: f32, z: f32, tilt_x: f32, tilt_y: f32,
        r: f32, g: f32, b: f32, a: f32, layer: i32,
    ) -> i64, else 0;
    // Answers a negative `HOST_ERR_*` when refused, and 0 when nothing shows.
    fn emit_mesh3d_buffers(
        parent_id: i64, layer: i32, desc_ptr: *const crate::Mesh3dDesc,
        vertices_ptr: *const crate::Mesh3dVertex, vertex_count: u32,
        indices_ptr: *const u16, index_count: u32,
        lights_ptr: *const crate::Mesh3dLight, light_count: u32,
    ) -> i64, else crate::HOST_ERR_WRONG_PHASE as i64;

    // World modules only.
    fn host_event_count() -> i32, else 0;
    fn host_event_kind(index: i32) -> i32, else 0;
    fn host_event_id(index: i32) -> i64, else 0;
    fn host_event_value(index: i32, field: i32) -> f32, else 0.0;
    fn host_event_time_ms(index: i32) -> f64, else 0.0;
    fn host_viewport_x() -> f32, else 0.0;
    fn host_viewport_y() -> f32, else 0.0;
    fn host_set_next_wake_ms(delay_ms: i32) -> (), else ();
    fn audio_play_synth(
        waveform: i32, frequency_hz: f32, duration_ms: f32, gain: f32,
        attack_ms: f32, decay_ms: f32, brightness: f32, pan: f32,
    ) -> i32, else -1;
    fn host_window_count() -> u32, else 0;
    fn host_window_rect(index: u32, out_ptr: *mut u8) -> i32, else crate::HOST_ERR_FORBIDDEN;
    // Answers 1 and writes two `f32`, or 0 where the transition leads nowhere.
    fn host_lattice_target(out_ptr: *mut f32) -> i32, else 0;
    fn host_text_asset_len(asset_index: u32) -> i32, else crate::HOST_ERR_OUT_OF_RANGE;
    fn host_read_text_asset(
        asset_index: u32, offset: u32, out_ptr: *mut u8, out_len: u32,
    ) -> i32, else crate::HOST_ERR_OUT_OF_RANGE;
    fn host_measure_background_text(
        text_ptr: *const u8, text_len: u32, font_px: f32, out_ptr: *mut u8,
    ) -> i32, else crate::HOST_ERR_WRONG_PHASE;
    fn host_emit_background_text(
        layer: i32, x: f32, y: f32, font_px: f32, rgba_u32: u32,
        text_ptr: *const u8, text_len: u32,
    ) -> i32, else crate::HOST_ERR_WRONG_PHASE;
    fn emit_vector_path(
        layer: i32, commands_ptr: *const u8, command_count: u32, flags: u32,
        fill_rgba: u32, stroke_rgba: u32, stroke_width: f32, miter_limit: f32, opacity: f32,
    ) -> i32, else crate::HOST_ERR_WRONG_PHASE;
    fn write_data_texture(
        slot: u32, width: u32, height: u32, rgba32f_ptr: *const f32, len_bytes: u32,
    ) -> i32, else crate::HOST_ERR_WRONG_PHASE;
    // A vector path in a group, a chrome slot's among them.
    fn emit_vector_path_in(
        parent_id: i64, layer: i32, commands_ptr: *const u8, command_count: u32, flags: u32,
        fill_rgba: u32, stroke_rgba: u32, stroke_width: f32, miter_limit: f32, opacity: f32,
    ) -> i32, else crate::HOST_ERR_WRONG_PHASE;
    // The unused chrome of the output being drawn, while `world_render_output` runs.
    fn host_chrome_slot_count() -> i32, else 0;
    fn host_chrome_slot_info(index: i32, out_ptr: *mut u8) -> i32, else crate::HOST_ERR_WRONG_PHASE;
    fn host_chrome_slot_control(slot_index: i32, control_index: i32) -> i64, else 0;
    // Answers the slot's group, or a negative `HOST_ERR_*` when refused.
    fn host_emit_chrome_slot_group(slot_id: i64, opacity: f32) -> i64,
        else crate::HOST_ERR_WRONG_PHASE as i64;

    // Every module: the shader id of the bundle's material at `index` in the bundle's own order,
    // or 0 past the end.
    fn host_material_id(index: i32) -> i64, else 0;

    // Every module: the resource id of the bundle's asset at `index` in the bundle's own order,
    // or 0 past the end.
    fn host_asset_id(index: i32) -> i64, else 0;
}
