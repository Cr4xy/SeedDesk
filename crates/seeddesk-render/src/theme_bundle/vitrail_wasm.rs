//! Deterministic WebAssembly module shipped with the Vitrail cathedral theme.
//!
//! Built directly from audited bytecode assembly with zero external toolchain
//! dependencies and cached once per process. On each frame it reads the
//! sandbox's viewport, clock and privacy-filtered pointer, then emits four
//! hanging clusters of backlit rose-window medallions and 3D faceted stained-
//! glass crystals (`emit_mesh3d_crystal`) on `AmbientForeground`. Each
//! ornament is an independent top-level node so the sandbox's anti-spoofing
//! sanitizer strips only whichever single corner a window or control covers,
//! leaving the open cathedral margins alive and automatically silencing
//! everything under Reduce Motion, High Contrast, Screen Effects off,
//! ExclusiveLock or private input.

use std::sync::OnceLock;

use super::loader::derive_bundle_resource_id;
use crate::sandbox::{DecorationLayer, HOST_MODULE_NAME};

/// Path under which Vitrail's built-in bundle carries its WebAssembly module.
pub const VITRAIL_WASM_PATH: &str = "wasm/vitrail.wasm";

/// Returns the deterministic bytes of Vitrail's built-in 3D cathedral module.
pub fn vitrail_wasm_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(build_vitrail_wasm).as_slice()
}

// WebAssembly binary format constants.
const VAL_I32: u8 = 0x7F;
const VAL_I64: u8 = 0x7E;
const VAL_F32: u8 = 0x7D;
const VAL_F64: u8 = 0x7C;

const OP_IF_VOID: [u8; 2] = [0x04, 0x40];
const OP_END: u8 = 0x0B;
const OP_RETURN: u8 = 0x0F;
const OP_CALL: u8 = 0x10;
const OP_DROP: u8 = 0x1A;
const OP_LOCAL_GET: u8 = 0x20;
const OP_LOCAL_SET: u8 = 0x21;
const OP_LOCAL_TEE: u8 = 0x22;
const OP_I32_CONST: u8 = 0x41;
const OP_I64_CONST: u8 = 0x42;
const OP_F32_CONST: u8 = 0x43;
const OP_F64_CONST: u8 = 0x44;
const OP_F32_LT: u8 = 0x5D;
const OP_I32_OR: u8 = 0x72;
const OP_F32_ABS: u8 = 0x8B;
const OP_F32_FLOOR: u8 = 0x8E;
const OP_F32_ADD: u8 = 0x92;
const OP_F32_SUB: u8 = 0x93;
const OP_F32_MUL: u8 = 0x94;
const OP_F32_DIV: u8 = 0x95;
const OP_F32_MIN: u8 = 0x96;
const OP_F32_MAX: u8 = 0x97;
const OP_F64_MUL: u8 = 0xA2;
const OP_F32_DEMOTE_F64: u8 = 0xB6;

fn push_uleb(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn push_sleb32(mut value: i32, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn push_sleb64(mut value: i64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn push_str(text: &str, out: &mut Vec<u8>) {
    push_uleb(text.len() as u32, out);
    out.extend_from_slice(text.as_bytes());
}

fn push_section(id: u8, payload: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    push_uleb(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

fn i32_const(v: i32, out: &mut Vec<u8>) {
    out.push(OP_I32_CONST);
    push_sleb32(v, out);
}

fn i64_const(v: i64, out: &mut Vec<u8>) {
    out.push(OP_I64_CONST);
    push_sleb64(v, out);
}

fn f32_const(v: f32, out: &mut Vec<u8>) {
    out.push(OP_F32_CONST);
    out.extend_from_slice(&v.to_le_bytes());
}

fn f64_const(v: f64, out: &mut Vec<u8>) {
    out.push(OP_F64_CONST);
    out.extend_from_slice(&v.to_le_bytes());
}

fn local_get(idx: u32, out: &mut Vec<u8>) {
    out.push(OP_LOCAL_GET);
    push_uleb(idx, out);
}

fn local_set(idx: u32, out: &mut Vec<u8>) {
    out.push(OP_LOCAL_SET);
    push_uleb(idx, out);
}

fn local_tee(idx: u32, out: &mut Vec<u8>) {
    out.push(OP_LOCAL_TEE);
    push_uleb(idx, out);
}

fn call(idx: u32, out: &mut Vec<u8>) {
    out.push(OP_CALL);
    push_uleb(idx, out);
}

/// Emits `(f32_local * scale + bias)` onto the stack.
fn linear(local: u32, scale: f32, bias: f32, out: &mut Vec<u8>) {
    local_get(local, out);
    f32_const(scale, out);
    out.push(OP_F32_MUL);
    if bias != 0.0 {
        f32_const(bias, out);
        out.push(OP_F32_ADD);
    }
}

/// Emits `sin_approx(t * freq + phase) * amp` onto the stack.
fn wave(fn_sin: u32, local_t: u32, freq: f32, phase: f32, amp: f32, out: &mut Vec<u8>) {
    linear(local_t, freq, phase, out);
    call(fn_sin, out);
    f32_const(amp, out);
    out.push(OP_F32_MUL);
}

/// Specification for one floating 3D cathedral crystal prism.
struct CrystalSpec {
    /// Anchor from left (if `from_right == false`) or right edge (`true`).
    from_right: bool,
    x_offset: f32,
    /// Anchor from top (`from_bottom == false`) or bottom edge (`true`).
    from_bottom: bool,
    y_offset: f32,
    rx: f32,
    ry: f32,
    z: f32,
    bob_freq: f32,
    bob_phase: f32,
    bob_amp: f32,
    rot_x_base: f32,
    rot_x_ptr: f32,
    rot_y_speed: f32,
    rot_y_phase: f32,
    rot_y_ptr: f32,
    rot_z_amp: f32,
    rgba: [f32; 4],
}

/// Specification for one backlit rose-window SVG seal behind a crystal cluster.
struct SealSpec {
    from_right: bool,
    x_offset: f32,
    from_bottom: bool,
    y_offset: f32,
    size: f32,
    bob_freq: f32,
    bob_phase: f32,
    bob_amp: f32,
    rgba: [f32; 4],
}

/// Specification for one 3D metallic-gold armillary astrolabe orbiting a hero crystal.
struct AstrolabeSpec {
    from_right: bool,
    x_offset: f32,
    from_bottom: bool,
    y_offset: f32,
    outer_r: f32,
    band: f32,
    z: f32,
    bob_freq: f32,
    bob_phase: f32,
    bob_amp: f32,
    rot_x_base: f32,
    rot_x_ptr: f32,
    rot_y_speed: f32,
    rot_y_phase: f32,
    rot_y_ptr: f32,
    rot_z_speed: f32,
    rot_z_phase: f32,
    rgba: [f32; 4],
}

/// Specification for one sculpted 3D 12-petal cathedral crown rosette along the top clerestory.
struct RosetteSpec {
    /// Horizontal offset from the viewport's top-center (`vw * 0.5 + x_from_center`).
    x_from_center: f32,
    y_offset: f32,
    outer_r: f32,
    thickness: f32,
    z: f32,
    bob_freq: f32,
    bob_phase: f32,
    bob_amp: f32,
    rot_x_base: f32,
    rot_x_ptr: f32,
    rot_y_ptr: f32,
    rot_z_speed: f32,
    rot_z_phase: f32,
    rgba: [f32; 4],
}

fn push_anchor(from_far: bool, local_dim: u32, offset: f32, out: &mut Vec<u8>) {
    if from_far {
        local_get(local_dim, out);
        f32_const(offset, out);
        out.push(OP_F32_SUB);
    } else {
        f32_const(offset, out);
    }
}

/// Fast pure-WASM `sin_approx(x: f32) -> f32` accurate to < 0.001 over all `x`.
fn build_sin_approx_body() -> Vec<u8> {
    // param 0: x (f32); local 1: y (f32)
    let mut b = Vec::new();
    // 1 local declaration group: 1 x f32
    push_uleb(1, &mut b);
    push_uleb(1, &mut b);
    b.push(VAL_F32);

    let pi = std::f32::consts::PI;
    let two_pi = std::f32::consts::TAU;
    let inv_two_pi = 1.0 / two_pi;
    let b_coeff = 4.0 / pi;
    let c_coeff = -4.0 / (pi * pi);

    // x = x - two_pi * floor((x + pi) * inv_two_pi)
    local_get(0, &mut b);
    f32_const(two_pi, &mut b);
    local_get(0, &mut b);
    f32_const(pi, &mut b);
    b.push(OP_F32_ADD);
    f32_const(inv_two_pi, &mut b);
    b.push(OP_F32_MUL);
    b.push(OP_F32_FLOOR);
    b.push(OP_F32_MUL);
    b.push(OP_F32_SUB);
    local_tee(0, &mut b);

    // y = b_coeff * x + c_coeff * x * abs(x)
    f32_const(b_coeff, &mut b);
    b.push(OP_F32_MUL);
    f32_const(c_coeff, &mut b);
    local_get(0, &mut b);
    b.push(OP_F32_MUL);
    local_get(0, &mut b);
    b.push(OP_F32_ABS);
    b.push(OP_F32_MUL);
    b.push(OP_F32_ADD);
    local_tee(1, &mut b);

    // result = 0.225 * (y * abs(y) - y) + y
    local_get(1, &mut b);
    b.push(OP_F32_ABS);
    b.push(OP_F32_MUL);
    local_get(1, &mut b);
    b.push(OP_F32_SUB);
    f32_const(0.225, &mut b);
    b.push(OP_F32_MUL);
    local_get(1, &mut b);
    b.push(OP_F32_ADD);
    b.push(OP_END);
    b
}

fn build_vitrail_wasm() -> Vec<u8> {
    let rosette_id = derive_bundle_resource_id("vitrail", "vitrail-rosette").0 as i64;
    let layer = DecorationLayer::AmbientForeground as i32;

    // Function type signatures:
    // 0: () -> (f64)                                      host_time_ms
    // 1: () -> (f32)                                      host_pointer_x/y, viewport_w/h
    // 2: (i64,i64,f32*8,i32) -> (i64)                     emit_image_asset
    // 3: (i64,f32*12,i32) -> (i64)                        emit_mesh3d_crystal
    // 4: (f32) -> (f32)                                   sin_approx
    // 5: () -> ()                                         on_frame
    let types: &[(&[u8], &[u8])] = &[
        (&[], &[VAL_F64]),
        (&[], &[VAL_F32]),
        (
            &[
                VAL_I64, VAL_I64, VAL_F32, VAL_F32, VAL_F32, VAL_F32, VAL_F32, VAL_F32, VAL_F32,
                VAL_F32, VAL_I32,
            ],
            &[VAL_I64],
        ),
        (
            &[
                VAL_I64, VAL_F32, VAL_F32, VAL_F32, VAL_F32, VAL_F32, VAL_F32, VAL_F32, VAL_F32,
                VAL_F32, VAL_F32, VAL_F32, VAL_F32, VAL_I32,
            ],
            &[VAL_I64],
        ),
        (&[VAL_F32], &[VAL_F32]),
        (&[], &[]),
    ];

    let imports: &[(&str, u32)] = &[
        ("host_time_ms", 0),          // fn 0
        ("host_pointer_x", 1),        // fn 1
        ("host_pointer_y", 1),        // fn 2
        ("host_viewport_w", 1),       // fn 3
        ("host_viewport_h", 1),       // fn 4
        ("emit_image_asset", 2),      // fn 5
        ("emit_mesh3d_crystal", 3),   // fn 6
        ("emit_mesh3d_astrolabe", 3), // fn 7
        ("emit_mesh3d_rosette", 3),   // fn 8
    ];
    const FN_TIME: u32 = 0;
    const FN_PX: u32 = 1;
    const FN_PY: u32 = 2;
    const FN_VW: u32 = 3;
    const FN_VH: u32 = 4;
    const FN_IMAGE: u32 = 5;
    const FN_CRYSTAL: u32 = 6;
    const FN_ASTROLABE: u32 = 7;
    const FN_ROSETTE: u32 = 8;
    const FN_SIN: u32 = 9;
    const FN_ON_FRAME: u32 = 10;

    let seals = [
        // Upper-right Chartres sapphire-gold rose seal.
        SealSpec {
            from_right: true,
            x_offset: 78.0,
            from_bottom: false,
            y_offset: 80.0,
            size: 64.0,
            bob_freq: 0.95,
            bob_phase: 0.0,
            bob_amp: 4.0,
            rgba: [0.68, 0.86, 1.0, 0.72],
        },
        // Upper-left warm ruby-gold rose seal.
        SealSpec {
            from_right: false,
            x_offset: 78.0,
            from_bottom: false,
            y_offset: 80.0,
            size: 56.0,
            bob_freq: 0.88,
            bob_phase: 1.7,
            bob_amp: 4.0,
            rgba: [1.0, 0.80, 0.46, 0.68],
        },
        // Lower-left cathedral emerald-gold rose seal framing the emerald crystal.
        SealSpec {
            from_right: false,
            x_offset: 74.0,
            from_bottom: true,
            y_offset: 122.0,
            size: 54.0,
            bob_freq: 0.92,
            bob_phase: 3.4,
            bob_amp: 4.0,
            rgba: [0.42, 0.94, 0.78, 0.66],
        },
    ];

    let astrolabes = [
        // Upper-right gilded gold armillary astrolabe orbiting the Chartres sapphire crystal.
        AstrolabeSpec {
            from_right: true,
            x_offset: 78.0,
            from_bottom: false,
            y_offset: 80.0,
            outer_r: 42.0,
            band: 4.6,
            z: 24.0,
            bob_freq: 1.05,
            bob_phase: 0.2,
            bob_amp: 5.5,
            rot_x_base: 0.56,
            rot_x_ptr: -0.45,
            rot_y_speed: -0.46,
            rot_y_phase: 0.35,
            rot_y_ptr: -0.50,
            rot_z_speed: 0.28,
            rot_z_phase: 0.15,
            rgba: [1.0, 0.84, 0.38, 0.95],
        },
        // Upper-left rose-gold armillary astrolabe orbiting the Venetian ruby crystal.
        AstrolabeSpec {
            from_right: false,
            x_offset: 78.0,
            from_bottom: false,
            y_offset: 80.0,
            outer_r: 40.0,
            band: 4.4,
            z: 24.0,
            bob_freq: 1.00,
            bob_phase: 2.1,
            bob_amp: 5.5,
            rot_x_base: -0.52,
            rot_x_ptr: 0.44,
            rot_y_speed: 0.44,
            rot_y_phase: 1.65,
            rot_y_ptr: 0.48,
            rot_z_speed: -0.26,
            rot_z_phase: 1.1,
            rgba: [1.0, 0.78, 0.44, 0.95],
        },
        // Lower-left antique celestial-gold armillary astrolabe orbiting the emerald crystal.
        AstrolabeSpec {
            from_right: false,
            x_offset: 74.0,
            from_bottom: true,
            y_offset: 122.0,
            outer_r: 36.0,
            band: 4.0,
            z: 22.0,
            bob_freq: 1.04,
            bob_phase: 5.0,
            bob_amp: 5.0,
            rot_x_base: 0.48,
            rot_x_ptr: -0.40,
            rot_y_speed: -0.42,
            rot_y_phase: 2.8,
            rot_y_ptr: 0.46,
            rot_z_speed: 0.24,
            rot_z_phase: 2.2,
            rgba: [0.96, 0.86, 0.44, 0.94],
        },
        // Lower-right champagne-gold armillary astrolabe orbiting the royal amethyst crystal.
        AstrolabeSpec {
            from_right: true,
            x_offset: 78.0,
            from_bottom: true,
            y_offset: 178.0,
            outer_r: 40.0,
            band: 4.4,
            z: 22.0,
            bob_freq: 0.98,
            bob_phase: 3.1,
            bob_amp: 5.0,
            rot_x_base: -0.50,
            rot_x_ptr: 0.42,
            rot_y_speed: 0.45,
            rot_y_phase: 0.95,
            rot_y_ptr: -0.48,
            rot_z_speed: -0.25,
            rot_z_phase: 3.4,
            rgba: [1.0, 0.87, 0.50, 0.95],
        },
    ];

    let rosettes = [
        // Top-center sovereign gilded cathedral crown rosette.
        RosetteSpec {
            x_from_center: 0.0,
            y_offset: 56.0,
            outer_r: 34.0,
            thickness: 8.5,
            z: 34.0,
            bob_freq: 0.86,
            bob_phase: 0.5,
            bob_amp: 3.8,
            rot_x_base: 0.24,
            rot_x_ptr: 0.36,
            rot_y_ptr: 0.44,
            rot_z_speed: 0.22,
            rot_z_phase: 0.0,
            rgba: [1.0, 0.86, 0.42, 0.95],
        },
        // Top-center-left Chartres sapphire clerestory crown rosette.
        RosetteSpec {
            x_from_center: -88.0,
            y_offset: 44.0,
            outer_r: 18.0,
            thickness: 5.0,
            z: 42.0,
            bob_freq: 1.08,
            bob_phase: 2.0,
            bob_amp: 3.2,
            rot_x_base: 0.20,
            rot_x_ptr: 0.40,
            rot_y_ptr: -0.42,
            rot_z_speed: -0.34,
            rot_z_phase: 0.7,
            rgba: [0.38, 0.72, 1.0, 0.94],
        },
        // Top-center-right royal amethyst-rose clerestory crown rosette.
        RosetteSpec {
            x_from_center: 88.0,
            y_offset: 44.0,
            outer_r: 18.0,
            thickness: 5.0,
            z: 42.0,
            bob_freq: 1.04,
            bob_phase: 3.9,
            bob_amp: 3.2,
            rot_x_base: 0.20,
            rot_x_ptr: 0.40,
            rot_y_ptr: 0.42,
            rot_z_speed: 0.34,
            rot_z_phase: 1.4,
            rgba: [0.84, 0.42, 1.0, 0.94],
        },
    ];

    let crystals = [
        // Upper-right main Chartres sapphire cathedral crystal.
        CrystalSpec {
            from_right: true,
            x_offset: 78.0,
            from_bottom: false,
            y_offset: 80.0,
            rx: 22.0,
            ry: 36.0,
            z: 42.0,
            bob_freq: 1.05,
            bob_phase: 0.2,
            bob_amp: 5.5,
            rot_x_base: 0.22,
            rot_x_ptr: 0.42,
            rot_y_speed: 0.65,
            rot_y_phase: 0.4,
            rot_y_ptr: 0.55,
            rot_z_amp: 0.14,
            rgba: [0.32, 0.62, 1.0, 0.92],
        },
        // Upper-right gilded gold satellite crystal.
        CrystalSpec {
            from_right: true,
            x_offset: 112.0,
            from_bottom: false,
            y_offset: 122.0,
            rx: 11.0,
            ry: 18.0,
            z: 56.0,
            bob_freq: 1.35,
            bob_phase: 1.4,
            bob_amp: 4.5,
            rot_x_base: -0.18,
            rot_x_ptr: 0.48,
            rot_y_speed: -1.12,
            rot_y_phase: 1.1,
            rot_y_ptr: -0.60,
            rot_z_amp: 0.18,
            rgba: [1.0, 0.82, 0.34, 0.94],
        },
        // Upper-right Venetian ruby satellite crystal.
        CrystalSpec {
            from_right: true,
            x_offset: 120.0,
            from_bottom: false,
            y_offset: 50.0,
            rx: 9.0,
            ry: 15.0,
            z: 50.0,
            bob_freq: 1.22,
            bob_phase: 2.8,
            bob_amp: 4.0,
            rot_x_base: 0.28,
            rot_x_ptr: -0.40,
            rot_y_speed: 0.96,
            rot_y_phase: 2.2,
            rot_y_ptr: 0.48,
            rot_z_amp: 0.16,
            rgba: [0.92, 0.26, 0.48, 0.92],
        },
        // Lower-right royal amethyst crystal (crowning the bottom-right lancet emblem).
        CrystalSpec {
            from_right: true,
            x_offset: 78.0,
            from_bottom: true,
            y_offset: 178.0,
            rx: 20.0,
            ry: 34.0,
            z: 36.0,
            bob_freq: 0.98,
            bob_phase: 3.1,
            bob_amp: 5.0,
            rot_x_base: -0.20,
            rot_x_ptr: 0.38,
            rot_y_speed: -0.58,
            rot_y_phase: 0.9,
            rot_y_ptr: 0.50,
            rot_z_amp: 0.12,
            rgba: [0.72, 0.42, 1.0, 0.95],
        },
        // Lower-right emerald-teal satellite crystal.
        CrystalSpec {
            from_right: true,
            x_offset: 114.0,
            from_bottom: true,
            y_offset: 212.0,
            rx: 11.0,
            ry: 18.0,
            z: 48.0,
            bob_freq: 1.28,
            bob_phase: 4.4,
            bob_amp: 4.0,
            rot_x_base: 0.16,
            rot_x_ptr: -0.45,
            rot_y_speed: 1.05,
            rot_y_phase: 2.7,
            rot_y_ptr: -0.52,
            rot_z_amp: 0.17,
            rgba: [0.22, 0.90, 0.72, 0.95],
        },
        // Upper-left Venetian ruby main crystal.
        CrystalSpec {
            from_right: false,
            x_offset: 78.0,
            from_bottom: false,
            y_offset: 80.0,
            rx: 20.0,
            ry: 34.0,
            z: 40.0,
            bob_freq: 1.00,
            bob_phase: 2.1,
            bob_amp: 5.5,
            rot_x_base: 0.20,
            rot_x_ptr: 0.40,
            rot_y_speed: -0.60,
            rot_y_phase: 1.8,
            rot_y_ptr: 0.55,
            rot_z_amp: 0.14,
            rgba: [0.94, 0.28, 0.50, 0.92],
        },
        // Upper-left Chartres sapphire satellite crystal.
        CrystalSpec {
            from_right: false,
            x_offset: 112.0,
            from_bottom: false,
            y_offset: 120.0,
            rx: 10.0,
            ry: 17.0,
            z: 52.0,
            bob_freq: 1.30,
            bob_phase: 3.7,
            bob_amp: 4.2,
            rot_x_base: -0.16,
            rot_x_ptr: 0.46,
            rot_y_speed: 1.10,
            rot_y_phase: 0.6,
            rot_y_ptr: -0.50,
            rot_z_amp: 0.18,
            rgba: [0.38, 0.72, 1.0, 0.94],
        },
        // Lower-left cathedral emerald crystal (clear of bottom bar).
        CrystalSpec {
            from_right: false,
            x_offset: 74.0,
            from_bottom: true,
            y_offset: 122.0,
            rx: 18.0,
            ry: 30.0,
            z: 36.0,
            bob_freq: 1.04,
            bob_phase: 5.0,
            bob_amp: 5.0,
            rot_x_base: -0.18,
            rot_x_ptr: 0.36,
            rot_y_speed: 0.62,
            rot_y_phase: 3.3,
            rot_y_ptr: -0.48,
            rot_z_amp: 0.13,
            rgba: [0.20, 0.86, 0.68, 0.92],
        },
        // Lower-left gilded gold satellite crystal.
        CrystalSpec {
            from_right: false,
            x_offset: 104.0,
            from_bottom: true,
            y_offset: 152.0,
            rx: 9.0,
            ry: 15.0,
            z: 46.0,
            bob_freq: 1.38,
            bob_phase: 0.8,
            bob_amp: 4.0,
            rot_x_base: 0.24,
            rot_x_ptr: -0.42,
            rot_y_speed: -1.08,
            rot_y_phase: 2.0,
            rot_y_ptr: 0.54,
            rot_z_amp: 0.16,
            rgba: [1.0, 0.84, 0.36, 0.94],
        },
        // Upper-left clerestory crown royal amethyst crystal.
        CrystalSpec {
            from_right: false,
            x_offset: 162.0,
            from_bottom: false,
            y_offset: 48.0,
            rx: 10.0,
            ry: 16.0,
            z: 52.0,
            bob_freq: 1.18,
            bob_phase: 1.1,
            bob_amp: 3.6,
            rot_x_base: 0.18,
            rot_x_ptr: 0.44,
            rot_y_speed: 0.92,
            rot_y_phase: 0.5,
            rot_y_ptr: -0.46,
            rot_z_amp: 0.15,
            rgba: [0.78, 0.50, 1.0, 0.94],
        },
        // Upper-right clerestory crown cathedral emerald crystal.
        CrystalSpec {
            from_right: true,
            x_offset: 166.0,
            from_bottom: false,
            y_offset: 48.0,
            rx: 10.0,
            ry: 16.0,
            z: 54.0,
            bob_freq: 1.14,
            bob_phase: 4.1,
            bob_amp: 3.6,
            rot_x_base: -0.22,
            rot_x_ptr: -0.44,
            rot_y_speed: -0.88,
            rot_y_phase: 2.6,
            rot_y_ptr: 0.48,
            rot_z_amp: 0.15,
            rgba: [0.24, 0.92, 0.72, 0.94],
        },
    ];

    // Build `on_frame` body.
    // Locals: 0 = t (f32), 1 = vw (f32), 2 = vh (f32), 3 = nx (f32), 4 = ny (f32)
    const L_T: u32 = 0;
    const L_VW: u32 = 1;
    const L_VH: u32 = 2;
    const L_NX: u32 = 3;
    const L_NY: u32 = 4;

    let mut body = Vec::new();
    // 1 local declaration group: 5 x f32
    push_uleb(1, &mut body);
    push_uleb(5, &mut body);
    body.push(VAL_F32);

    call(FN_VW, &mut body);
    local_set(L_VW, &mut body);
    call(FN_VH, &mut body);
    local_set(L_VH, &mut body);

    // Skip tiny canvases where corner ornaments would overlap.
    local_get(L_VW, &mut body);
    f32_const(240.0, &mut body);
    body.push(OP_F32_LT);
    local_get(L_VH, &mut body);
    f32_const(180.0, &mut body);
    body.push(OP_F32_LT);
    body.push(OP_I32_OR);
    body.extend_from_slice(&OP_IF_VOID);
    body.push(OP_RETURN);
    body.push(OP_END);

    // t = f32(host_time_ms() * 0.001)
    call(FN_TIME, &mut body);
    f64_const(0.001, &mut body);
    body.push(OP_F64_MUL);
    body.push(OP_F32_DEMOTE_F64);
    local_set(L_T, &mut body);

    // nx = clamp((host_pointer_x() / vw - 0.5) * 2.0, -1.0, 1.0)
    call(FN_PX, &mut body);
    local_get(L_VW, &mut body);
    body.push(OP_F32_DIV);
    f32_const(0.5, &mut body);
    body.push(OP_F32_SUB);
    f32_const(2.0, &mut body);
    body.push(OP_F32_MUL);
    f32_const(-1.0, &mut body);
    body.push(OP_F32_MAX);
    f32_const(1.0, &mut body);
    body.push(OP_F32_MIN);
    local_set(L_NX, &mut body);

    // ny = clamp((host_pointer_y() / vh - 0.5) * 2.0, -1.0, 1.0)
    call(FN_PY, &mut body);
    local_get(L_VH, &mut body);
    body.push(OP_F32_DIV);
    f32_const(0.5, &mut body);
    body.push(OP_F32_SUB);
    f32_const(2.0, &mut body);
    body.push(OP_F32_MUL);
    f32_const(-1.0, &mut body);
    body.push(OP_F32_MAX);
    f32_const(1.0, &mut body);
    body.push(OP_F32_MIN);
    local_set(L_NY, &mut body);

    // 1. Emit backlit rose-window SVG emblems behind the top corner crystals.
    for seal in &seals {
        let half = seal.size * 0.5;
        i64_const(0, &mut body); // parent_id = top-level
        i64_const(rosette_id, &mut body);
        // x = anchor - half - nx * 4.0 (gentle parallax opposite pointer)
        push_anchor(seal.from_right, L_VW, seal.x_offset, &mut body);
        f32_const(half, &mut body);
        body.push(OP_F32_SUB);
        linear(L_NX, -4.0, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // y = anchor - half + bob - ny * 4.0
        push_anchor(seal.from_bottom, L_VH, seal.y_offset, &mut body);
        f32_const(half, &mut body);
        body.push(OP_F32_SUB);
        wave(
            FN_SIN,
            L_T,
            seal.bob_freq,
            seal.bob_phase,
            seal.bob_amp,
            &mut body,
        );
        body.push(OP_F32_ADD);
        linear(L_NY, -4.0, 0.0, &mut body);
        body.push(OP_F32_ADD);
        f32_const(seal.size, &mut body);
        f32_const(seal.size, &mut body);
        for c in seal.rgba {
            f32_const(c, &mut body);
        }
        i32_const(layer, &mut body);
        call(FN_IMAGE, &mut body);
        body.push(OP_DROP);
    }

    // 2. Emit the 4 counter-rotating 3D metallic-gold armillary astrolabes framing the corner crystals.
    for astro in &astrolabes {
        i64_const(0, &mut body); // parent_id = top-level
                                 // cx = anchor + nx * 6.0 (tracks its hero crystal's parallax)
        push_anchor(astro.from_right, L_VW, astro.x_offset, &mut body);
        linear(L_NX, 6.0, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // cy = anchor + bob + ny * 6.0
        push_anchor(astro.from_bottom, L_VH, astro.y_offset, &mut body);
        wave(
            FN_SIN,
            L_T,
            astro.bob_freq,
            astro.bob_phase,
            astro.bob_amp,
            &mut body,
        );
        body.push(OP_F32_ADD);
        linear(L_NY, 6.0, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // outer_r, band, z
        f32_const(astro.outer_r, &mut body);
        f32_const(astro.band, &mut body);
        f32_const(astro.z, &mut body);
        // rot_x = base + ny * ptr
        linear(L_NY, astro.rot_x_ptr, astro.rot_x_base, &mut body);
        // rot_y = t * speed + phase + nx * ptr
        linear(L_T, astro.rot_y_speed, astro.rot_y_phase, &mut body);
        linear(L_NX, astro.rot_y_ptr, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // rot_z = t * speed + phase
        linear(L_T, astro.rot_z_speed, astro.rot_z_phase, &mut body);
        for ch in astro.rgba {
            f32_const(ch, &mut body);
        }
        i32_const(layer, &mut body);
        call(FN_ASTROLABE, &mut body);
        body.push(OP_DROP);
    }

    // 3. Emit the 11 floating 3D faceted stained-glass cathedral crystals.
    for c in &crystals {
        i64_const(0, &mut body); // parent_id = top-level
                                 // cx = anchor + nx * 6.0
        push_anchor(c.from_right, L_VW, c.x_offset, &mut body);
        linear(L_NX, 6.0, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // cy = anchor + bob + ny * 6.0
        push_anchor(c.from_bottom, L_VH, c.y_offset, &mut body);
        wave(FN_SIN, L_T, c.bob_freq, c.bob_phase, c.bob_amp, &mut body);
        body.push(OP_F32_ADD);
        linear(L_NY, 6.0, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // rx, ry, z
        f32_const(c.rx, &mut body);
        f32_const(c.ry, &mut body);
        f32_const(c.z, &mut body);
        // rot_x = base + ny * ptr
        linear(L_NY, c.rot_x_ptr, c.rot_x_base, &mut body);
        // rot_y = t * speed + phase + nx * ptr
        linear(L_T, c.rot_y_speed, c.rot_y_phase, &mut body);
        linear(L_NX, c.rot_y_ptr, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // rot_z = sin(t * 0.85 + phase) * rot_z_amp
        wave(FN_SIN, L_T, 0.85, c.bob_phase, c.rot_z_amp, &mut body);
        // r, g, b, a
        for ch in c.rgba {
            f32_const(ch, &mut body);
        }
        i32_const(layer, &mut body);
        call(FN_CRYSTAL, &mut body);
        body.push(OP_DROP);
    }

    // 4. Emit the 3 sculpted 3D 12-petal cathedral crown rosettes along the top clerestory.
    for ros in &rosettes {
        i64_const(0, &mut body); // parent_id = top-level
                                 // cx = vw * 0.5 + x_from_center + nx * 5.0
        linear(L_VW, 0.5, ros.x_from_center, &mut body);
        linear(L_NX, 5.0, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // cy = y_offset + bob + ny * 4.5
        f32_const(ros.y_offset, &mut body);
        wave(
            FN_SIN,
            L_T,
            ros.bob_freq,
            ros.bob_phase,
            ros.bob_amp,
            &mut body,
        );
        body.push(OP_F32_ADD);
        linear(L_NY, 4.5, 0.0, &mut body);
        body.push(OP_F32_ADD);
        // outer_r, thickness, z
        f32_const(ros.outer_r, &mut body);
        f32_const(ros.thickness, &mut body);
        f32_const(ros.z, &mut body);
        // rot_x = base + ny * ptr
        linear(L_NY, ros.rot_x_ptr, ros.rot_x_base, &mut body);
        // rot_y = nx * ptr + sin(t * 0.65 + phase) * 0.14
        linear(L_NX, ros.rot_y_ptr, 0.0, &mut body);
        wave(FN_SIN, L_T, 0.65, ros.bob_phase, 0.14, &mut body);
        body.push(OP_F32_ADD);
        // rot_z = t * speed + phase
        linear(L_T, ros.rot_z_speed, ros.rot_z_phase, &mut body);
        for ch in ros.rgba {
            f32_const(ch, &mut body);
        }
        i32_const(layer, &mut body);
        call(FN_ROSETTE, &mut body);
        body.push(OP_DROP);
    }

    body.push(OP_END);

    // Assemble the binary module.
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

    // Type section (1)
    let mut type_sec = Vec::new();
    push_uleb(types.len() as u32, &mut type_sec);
    for (params, results) in types {
        type_sec.push(0x60);
        push_uleb(params.len() as u32, &mut type_sec);
        type_sec.extend_from_slice(params);
        push_uleb(results.len() as u32, &mut type_sec);
        type_sec.extend_from_slice(results);
    }
    push_section(1, &type_sec, &mut wasm);

    // Import section (2)
    let mut imp_sec = Vec::new();
    push_uleb(imports.len() as u32, &mut imp_sec);
    for (name, ty_idx) in imports {
        push_str(HOST_MODULE_NAME, &mut imp_sec);
        push_str(name, &mut imp_sec);
        imp_sec.push(0x00); // func import
        push_uleb(*ty_idx, &mut imp_sec);
    }
    push_section(2, &imp_sec, &mut wasm);

    // Function section (3): fn 7 (type 4: sin_approx), fn 8 (type 5: on_frame)
    let mut fn_sec = Vec::new();
    push_uleb(2, &mut fn_sec);
    push_uleb(4, &mut fn_sec);
    push_uleb(5, &mut fn_sec);
    push_section(3, &fn_sec, &mut wasm);

    // Export section (7): "tick" -> func FN_ON_FRAME
    let mut exp_sec = Vec::new();
    push_uleb(1, &mut exp_sec);
    push_str("tick", &mut exp_sec);
    exp_sec.push(0x00); // func export
    push_uleb(FN_ON_FRAME, &mut exp_sec);
    push_section(7, &exp_sec, &mut wasm);

    // Code section (10)
    let sin_body = build_sin_approx_body();
    let mut code_sec = Vec::new();
    push_uleb(2, &mut code_sec);
    push_uleb(sin_body.len() as u32, &mut code_sec);
    code_sec.extend_from_slice(&sin_body);
    push_uleb(body.len() as u32, &mut code_sec);
    code_sec.extend_from_slice(&body);
    push_section(10, &code_sec, &mut wasm);

    wasm
}
