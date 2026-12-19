// One image laid over the part of a frame the viewport names.
//
// The image is premultiplied: transparent wherever what is under it shows
// through. One triangle covers the viewport; the sampler takes the nearest
// texel and clamps to the edge, so an image exactly the viewport's size lands
// on the frame pixel for pixel and the far side of it cannot bleed into the
// near one.

@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var image_sampler: sampler;

struct Covering {
    @builtin(position) place: vec4<f32>,
    @location(0) spot: vec2<f32>,
};

@vertex
fn layer_vertex(@builtin(vertex_index) corner: u32) -> Covering {
    // One triangle twice the size of the viewport, which is cheaper than two
    // and has no seam down the middle. The three corners take the values 0
    // and 2, so the viewport itself is the part of the image between 0 and 1
    // and the overhang is clamped to its edge.
    let spot = vec2<f32>(f32((corner << 1u) & 2u), f32(corner & 2u));
    var out: Covering;
    out.place = vec4<f32>(spot.x * 2.0 - 1.0, 1.0 - spot.y * 2.0, 0.0, 1.0);
    out.spot = spot;
    return out;
}

@fragment
fn layer_fragment(covering: Covering) -> @location(0) vec4<f32> {
    return textureSample(image, image_sampler, covering.spot);
}
