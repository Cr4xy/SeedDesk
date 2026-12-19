// Curves through space, drawn by the card as the orbit camera sees them.
//
// `crate::space` keeps every short stretch of every curve in a buffer once,
// when the line is worked out; this draws each stretch as a thin band facing
// the screen, the width the processor strokes a curve, faded along its edges
// over a pixel so it is as smooth as the processor's, and weaker the further
// it stands from the camera. Turning the camera changes only `camera`, so a
// frame of a drag is one pass over what the card already holds.
//
// Everything is in the picture's own pixels. Points are kept relative to the
// middle of what the curves fit in, which keeps single precision exact enough
// for a curve far from nought.

struct Camera {
    // The camera's right, with the picture's width in pixels.
    right_width: vec4<f32>,
    // The camera's up, with the picture's height in pixels.
    up_height: vec4<f32>,
    // The way it looks, with the nearest a point may be and still be drawn.
    forward_nearest: vec4<f32>,
    // Where it stands, with how many pixels one unit across the view is
    // worth one unit in front of it.
    eye_focal: vec4<f32>,
    // The middle of the picture, the latest time drawn, and half a curve's
    // width in pixels.
    middle_reach_half: vec4<f32>,
    // How near and far the curves' box stands, and how strong its furthest
    // part is drawn.
    depths: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;

struct Stretch {
    @location(0) start: vec3<f32>,
    @location(1) end: vec3<f32>,
    @location(2) time: f32,
    @location(3) colour: vec4<f32>,
};

struct Band {
    @builtin(position) position: vec4<f32>,
    // How far from the middle of the band, across it, in pixels.
    @location(0) across: f32,
    @location(1) colour: vec4<f32>,
};

// Where one point lands in the picture, and how far in front of the camera.
fn seen(point: vec3<f32>) -> vec3<f32> {
    let offset = point - camera.eye_focal.xyz;
    let depth = dot(offset, camera.forward_nearest.xyz);
    let focal = camera.eye_focal.w / max(depth, 1e-30);
    return vec3<f32>(
        camera.middle_reach_half.x + dot(offset, camera.right_width.xyz) * focal,
        camera.middle_reach_half.y - dot(offset, camera.up_height.xyz) * focal,
        depth,
    );
}

@vertex
fn curve_vertex(@builtin(vertex_index) corner: u32, stretch: Stretch) -> Band {
    var band: Band;
    let a = seen(stretch.start);
    let b = seen(stretch.end);
    // A stretch behind the camera, or one the curve has not reached by the
    // time the slider shows, is a band of no area.
    let nearest = camera.forward_nearest.w;
    if (a.z <= nearest || b.z <= nearest || stretch.time > camera.middle_reach_half.z) {
        band.position = vec4<f32>(2.0, 2.0, 0.0, 1.0);
        band.across = 0.0;
        band.colour = vec4<f32>(0.0);
        return band;
    }
    let along = b.xy - a.xy;
    let size = length(along);
    let direction = select(vec2<f32>(1.0, 0.0), along / size, size > 1e-6);
    let normal = vec2<f32>(-direction.y, direction.x);
    let reach = camera.middle_reach_half.w + 1.0;
    // Two triangles: the start's two corners and the end's.
    var ends = array<u32, 6>(0u, 1u, 0u, 0u, 1u, 1u);
    var sides = array<f32, 6>(-1.0, -1.0, 1.0, 1.0, -1.0, 1.0);
    let side = sides[corner];
    let base = select(a.xy - direction * reach, b.xy + direction * reach, ends[corner] == 1u);
    let place = base + normal * (side * reach);
    band.position = vec4<f32>(
        place.x / camera.right_width.w * 2.0 - 1.0,
        1.0 - place.y / camera.up_height.w * 2.0,
        0.0,
        1.0,
    );
    band.across = side * reach;
    let depth = (a.z + b.z) * 0.5;
    var strength = 1.0;
    if (camera.depths.y > camera.depths.x) {
        let share = clamp((depth - camera.depths.x) / (camera.depths.y - camera.depths.x), 0.0, 1.0);
        strength = 1.0 - share * (1.0 - camera.depths.z);
    }
    band.colour = vec4<f32>(stretch.colour.rgb, strength);
    return band;
}

@fragment
fn curve_fragment(band: Band) -> @location(0) vec4<f32> {
    let coverage = clamp(camera.middle_reach_half.w + 0.5 - abs(band.across), 0.0, 1.0);
    return vec4<f32>(band.colour.rgb, band.colour.a * coverage);
}
