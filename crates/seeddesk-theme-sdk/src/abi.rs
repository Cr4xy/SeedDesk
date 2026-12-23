//! The numbers of the `seeddesk_theme_v1` interface: limits, flags and the
//! codes a refused call answers. Each has the name and value it has in the
//! sandbox (`crates/seeddesk-render/src/sandbox/`).

/// The import module every host function lives in.
pub const HOST_MODULE_NAME: &str = "seeddesk_theme_v1";

/// Frozen public version of the `"seeddesk_theme_v1"` WebAssembly ABI.
pub const THEME_WASM_ABI_VERSION: u32 = 1;

/// Export that runs once per batch of events or wake-up: `() -> ()`.
pub const WORLD_STEP_EXPORT: &str = "world_step";
/// Export that draws one output: `(output_id: i32) -> ()`.
pub const WORLD_RENDER_EXPORT: &str = "world_render_output";
/// Optional export that bends a window: `(window_id_hash: i32, mode: i32,
/// progress: f32, width: f32, height: f32, cols: i32, rows: i32) -> i32`.
pub const WINDOW_LATTICE_EXPORT: &str = "eval_window_lattice";

pub const HOST_ERR_FORBIDDEN: i32 = -1;
pub const HOST_ERR_WRONG_PHASE: i32 = -2;
pub const HOST_ERR_OUT_OF_RANGE: i32 = -3;
pub const HOST_ERR_BAD_MEMORY: i32 = -4;
pub const HOST_ERR_INVALID_INPUT: i32 = -5;
pub const HOST_ERR_BUDGET_EXCEEDED: i32 = -6;

/// The most nodes one frame of one output may draw.
pub const MAX_SANDBOX_NODES: usize = 1024;
/// The most material passes among them.
pub const MAX_SANDBOX_MATERIAL_PASSES: usize = 8;
/// The most open windows a world sees at once.
pub const MAX_SANDBOX_WINDOWS: usize = 64;
/// Bytes `host_window_rect` writes: `id: u64`, `[x, y, w, h]: [f32; 4]`,
/// `focused: u32`.
pub const SANDBOX_WINDOW_RECT_BYTES: usize = 28;

/// Bytes `host_chrome_slot_info` writes: `slot_id: u64`, `kind: u32`,
/// `edge_flags: u32`, `bounds: [f32; 4]`, `anchor: [f32; 4]`,
/// `control_count: u32`, `active_control_index: i32` (-1 for none),
/// `anonymized_target_id: u64`, all little-endian.
pub const CHROME_SLOT_INFO_BYTES: usize = 64;
/// The most chrome slots one output hands a module.
pub const MAX_CHROME_SLOTS: usize = 64;
/// The most controls one chrome slot links.
pub const MAX_CHROME_SLOT_CONTROLS: usize = 16;

/// The most events one step receives.
pub const MAX_QUEUED_EVENTS: usize = 256;
/// The longest a world may sleep without being idle.
pub const MAX_NEXT_WAKE_MS: u32 = 60_000;

/// The most bytes one `host_read_text_asset` call copies.
pub const MAX_TEXT_ASSET_READ_BYTES: usize = 4096;
/// The longest line, in UTF-8 bytes, that can be measured.
pub const MAX_TEXT_MEASURE_BYTES: usize = 512;
/// The longest line, in UTF-8 bytes, that can be drawn.
pub const MAX_SANDBOX_TEXT_LINE_BYTES: usize = 512;
/// The most background text lines one frame of one output may draw.
pub const MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME: usize = 256;
/// The most characters those lines may have together.
pub const MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME: usize = 4096;
/// Font sizes are clamped into this range.
pub const MIN_SANDBOX_TEXT_FONT_PX: f32 = 6.0;
pub const MAX_SANDBOX_TEXT_FONT_PX: f32 = 144.0;

/// Wire size of one path command: a `u32` verb and six `f32`.
pub const SANDBOX_VECTOR_COMMAND_BYTES: usize = 28;
/// The most paths one frame of one output may draw.
pub const MAX_SANDBOX_VECTOR_PATHS_PER_FRAME: usize = 256;
/// The most commands one path may have.
pub const MAX_SANDBOX_VECTOR_PATH_COMMANDS: usize = 128;
/// The most commands all paths of one frame may have together.
pub const MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME: usize = 4096;
/// The widest stroke, in logical pixels.
pub const MAX_SANDBOX_STROKE_WIDTH: f32 = 256.0;
/// The largest miter limit.
pub const MAX_SANDBOX_MITER_LIMIT: f32 = 16.0;
/// How far past the output's edges a coordinate may lie before it is clamped.
pub const SANDBOX_VECTOR_SURFACE_MARGIN: f32 = 4096.0;

/// Flag: fill the path.
pub const VECTOR_PATH_FILL: u32 = 1;
/// Flag: stroke the path.
pub const VECTOR_PATH_STROKE: u32 = 1 << 1;
/// Flag: fill by the even-odd rule rather than non-zero.
pub const VECTOR_PATH_EVEN_ODD: u32 = 1 << 2;
/// Two bits from here: 0 butt, 1 round, 2 square line caps.
pub const VECTOR_PATH_CAP_SHIFT: u32 = 4;
/// Two bits from here: 0 miter, 1 round, 2 bevel line joins.
pub const VECTOR_PATH_JOIN_SHIFT: u32 = 6;

/// Wire size of a mesh's descriptor, [`Mesh3dDesc`](crate::Mesh3dDesc).
pub const SANDBOX_MESH3D_DESCRIPTOR_BYTES: usize = 56;
/// Wire size of one vertex, [`Mesh3dVertex`](crate::Mesh3dVertex).
pub const SANDBOX_MESH3D_VERTEX_BYTES: usize = 36;
/// Wire size of one index, a `u16`.
pub const SANDBOX_MESH3D_INDEX_BYTES: usize = 2;
/// Wire size of one light, [`Mesh3dLight`](crate::Mesh3dLight).
pub const SANDBOX_MESH3D_LIGHT_BYTES: usize = 28;
/// The most vertices one mesh may have.
pub const MAX_SANDBOX_MESH3D_VERTICES_PER_NODE: usize = 2048;
/// The most indices one mesh may have, three to a triangle.
pub const MAX_SANDBOX_MESH3D_INDICES_PER_NODE: usize = 6144;
/// The most vertices all meshes of one frame may have together.
pub const MAX_SANDBOX_MESH3D_VERTICES_PER_FRAME: usize = 4096;
/// The most indices all meshes of one frame may have together.
pub const MAX_SANDBOX_MESH3D_INDICES_PER_FRAME: usize = 12_288;
/// The most lights one mesh may have.
pub const MAX_SANDBOX_MESH3D_LIGHTS: usize = 4;
/// The most colours one mesh may have, each drawn as a node of its own.
pub const MAX_SANDBOX_MESH3D_COLORS: usize = 16;
/// The largest position, size, radius or texture coordinate, either way.
pub const MAX_SANDBOX_MESH3D_COORDINATE: f32 = 1.0e6;
/// The brightest light.
pub const MAX_SANDBOX_MESH3D_LIGHT_INTENSITY: f32 = 64.0;
/// Flag: leave out triangles whose back faces the viewer.
pub const MESH3D_CULL_BACK_FACES: u32 = 1;
/// Light kind: shines the same way everywhere.
pub const MESH3D_LIGHT_DIRECTIONAL: u32 = 0;
/// Light kind: shines from a place, up to its radius.
pub const MESH3D_LIGHT_POINT: u32 = 1;

/// How many data textures a world holds.
pub const MAX_DATA_TEXTURE_SLOTS: usize = 4;
/// The most bytes one data texture may have.
pub const MAX_DATA_TEXTURE_BYTES: usize = 64 * 1024;
/// Bytes per texel: four `f32`.
pub const DATA_TEXTURE_TEXEL_BYTES: usize = 16;
/// The most texels one data texture may have.
pub const MAX_DATA_TEXTURE_TEXELS: usize = MAX_DATA_TEXTURE_BYTES / DATA_TEXTURE_TEXEL_BYTES;

/// The fewest and most control points along either side of a window lattice.
pub const MIN_WINDOW_LATTICE_SIDE: u32 = 2;
pub const MAX_WINDOW_LATTICE_SIDE: u32 = 17;
/// The most control points a window lattice has.
pub const MAX_WINDOW_LATTICE_POINTS: usize =
    MAX_WINDOW_LATTICE_SIDE as usize * MAX_WINDOW_LATTICE_SIDE as usize;
/// The farthest a control point may move along either axis, in logical pixels.
pub const MAX_WINDOW_LATTICE_DISPLACEMENT: f32 = 4096.0;
/// The largest window side the host asks about, in logical pixels.
pub const MAX_WINDOW_LATTICE_EXTENT: f32 = 32_768.0;
/// The farthest, along either axis, [`lattice_target`](crate::lattice_target)
/// lies from the window's middle, in logical pixels.
pub const MAX_WINDOW_LATTICE_TARGET: f32 = 32_768.0;
/// The most fuel, roughly instructions, one `eval_window_lattice` call may
/// burn. A call that needs more ends the world.
pub const MAX_WINDOW_LATTICE_FUEL: u64 = 200_000;
/// Flag: shades follow the offsets.
pub const WINDOW_LATTICE_SHADE: u32 = 1;
/// Flag: interpolate smoothly between control points.
pub const WINDOW_LATTICE_SMOOTH: u32 = 2;

/// The most voices one step may start.
pub const MAX_SYNTH_VOICES_PER_STEP: usize = 16;
/// A voice's pitch, length and gain are clamped into these ranges.
pub const SYNTH_FREQUENCY_HZ: core::ops::RangeInclusive<f32> = 20.0..=16_000.0;
pub const SYNTH_DURATION_MS: core::ops::RangeInclusive<f32> = 1.0..=3_000.0;
pub const SYNTH_GAIN: core::ops::RangeInclusive<f32> = 0.0..=0.5;

/// Why the host refused a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostError {
    /// The person's settings, the lock screen or the layer rules forbid it.
    Forbidden,
    /// Not from the export that is running.
    WrongPhase,
    /// No such window, asset, offset or slot.
    OutOfRange,
    /// A pointer or length outside the module's memory.
    BadMemory,
    /// A number that is not finite, a disallowed character, a malformed path.
    InvalidInput,
    /// The frame's or the buffer's limit is used up.
    BudgetExceeded,
    /// A code newer than this SDK.
    Unknown(i32),
}

impl HostError {
    /// The error a negative answer stands for, or none for any other.
    #[must_use]
    pub const fn from_code(code: i32) -> Option<Self> {
        Some(match code {
            HOST_ERR_FORBIDDEN => Self::Forbidden,
            HOST_ERR_WRONG_PHASE => Self::WrongPhase,
            HOST_ERR_OUT_OF_RANGE => Self::OutOfRange,
            HOST_ERR_BAD_MEMORY => Self::BadMemory,
            HOST_ERR_INVALID_INPUT => Self::InvalidInput,
            HOST_ERR_BUDGET_EXCEEDED => Self::BudgetExceeded,
            code if code < 0 => Self::Unknown(code),
            _ => return None,
        })
    }

    #[must_use]
    pub const fn code(self) -> i32 {
        match self {
            Self::Forbidden => HOST_ERR_FORBIDDEN,
            Self::WrongPhase => HOST_ERR_WRONG_PHASE,
            Self::OutOfRange => HOST_ERR_OUT_OF_RANGE,
            Self::BadMemory => HOST_ERR_BAD_MEMORY,
            Self::InvalidInput => HOST_ERR_INVALID_INPUT,
            Self::BudgetExceeded => HOST_ERR_BUDGET_EXCEEDED,
            Self::Unknown(code) => code,
        }
    }

    /// Splits an answer into its count and its error.
    pub(crate) fn check(answer: i32) -> Result<usize, Self> {
        match Self::from_code(answer) {
            Some(error) => Err(error),
            None => Ok(answer as usize),
        }
    }
}

impl core::fmt::Display for HostError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::Forbidden => "the host does not allow this call here",
            Self::WrongPhase => "the call does not belong to the running export",
            Self::OutOfRange => "the index or offset is out of range",
            Self::BadMemory => "the pointer or length is outside the module's memory",
            Self::InvalidInput => "a number, text or path is not valid",
            Self::BudgetExceeded => "the limit for this frame or buffer is used up",
            Self::Unknown(code) => return write!(formatter, "the host answered {code}"),
        })
    }
}

impl core::error::Error for HostError {}
