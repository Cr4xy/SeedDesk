struct Screen { size: vec4<f32> }
@group(0) @binding(0) var<uniform> screen: Screen;
@group(1) @binding(0) var picture: texture_2d<f32>;
struct Input {
    @location(0) rect: vec4<f32>,
    @location(1) clip: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) source: vec4<f32>,
    @location(4) options: vec4<f32>,
}
struct Output {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) clip: vec4<f32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) source: vec4<f32>,
    @location(4) @interpolate(flat) options: vec4<f32>,
}
@vertex fn vertex(input: Input, @builtin(vertex_index) index: u32) -> Output {
    let corners = array<vec2<f32>, 6>(vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(0.,1.),vec2(1.,0.),vec2(1.,1.));
    let point = mix(input.rect.xy, input.rect.zw, corners[index]);
    return Output(vec4(point.x / screen.size.x * 2. - 1., 1. - point.y / screen.size.y * 2., 0., 1.), input.rect, input.clip, input.color, input.source, input.options);
}
fn linear_channel(value: vec3<f32>) -> vec3<f32> {
    return select(pow((value + vec3(.055)) / 1.055, vec3(2.4)), value / 12.92, value <= vec3(.04045));
}
@fragment fn fragment(input: Output) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < input.clip.xy) || any(p >= input.clip.zw) { discard; }
    var color = input.color;
    if input.options.x == 1. {
        // Which source texels one destination pixel covers: the same span the
        // software canvas computes in `source_span`, and computed the same
        // way, in integers. A float division is not safe here. Where a
        // destination pixel lands exactly on a texel — every glyph, and any
        // picture drawn at its own size — the ratio has to come back as the
        // whole number it was given, and a GPU that divides through an
        // approximate reciprocal returns a hair less than that for half of
        // all sizes. `floor` then reads the texel before the right one, so
        // the glyph repeats its first row and loses its last, which at
        // reading sizes is a letter with a smeared edge.
        let size = max(vec2<i32>(input.rect.zw - input.rect.xy), vec2<i32>(1));
        let local = vec2<i32>(floor(p - input.rect.xy));
        let source_size = max(vec2<i32>(input.source.zw), vec2<i32>(1));
        let first = clamp(local * source_size / size, vec2<i32>(0), source_size - vec2<i32>(1));
        let last = min(max((local + vec2<i32>(1)) * source_size / size, first + vec2<i32>(1)), source_size);
        var sum = vec4<f32>(0.);
        var count = 0.;
        // Box sampling preserves fine screenshot text when images shrink.
        // Large images are bounded by the existing picture decoder.
        for (var y = first.y; y < last.y; y++) {
            for (var x = first.x; x < last.x; x++) {
                sum += textureLoad(picture, vec2<i32>(input.source.xy) + vec2(x,y), 0);
                count += 1.;
            }
        }
        color *= sum / max(count, 1.);
    } else if input.options.y > 0. {
        let local = p - input.rect.xy;
        let size = input.rect.zw - input.rect.xy;
        let radius = input.options.y;
        let offset = max(vec2(radius) - local, local - (size - vec2(radius)));
        let distance = length(max(offset, vec2(0.))) - radius;
        let coverage = round(clamp(.5 - distance, 0., 1.) * 255.) / 255.;
        color.a *= coverage;
    }
    if input.options.z == 1. { color = vec4(linear_channel(color.rgb), color.a); }
    return color;
}

// A box drawn by its own shape, measured exactly as the processor measures
// it (`seeddesk_ui::appearance::skin::geometry`), in device pixels with one
// device pixel to smooth an edge over.
struct ShapeInput {
    @location(0) rect: vec4<f32>,
    @location(1) clip: vec4<f32>,
    @location(2) bounds: vec4<f32>,
    @location(3) corners: vec4<f32>,
    @location(4) fill: vec4<f32>,
    @location(5) fill_to: vec4<f32>,
    @location(6) gradient: vec4<f32>,
    @location(7) options: vec4<f32>,
    @location(8) edge: vec4<f32>,
    @location(9) glow: vec4<f32>,
    @location(10) glow_geometry: vec4<f32>,
}
struct ShapeOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) clip: vec4<f32>,
    @location(1) @interpolate(flat) bounds: vec4<f32>,
    @location(2) @interpolate(flat) corners: vec4<f32>,
    @location(3) @interpolate(flat) fill: vec4<f32>,
    @location(4) @interpolate(flat) fill_to: vec4<f32>,
    @location(5) @interpolate(flat) gradient: vec4<f32>,
    @location(6) @interpolate(flat) options: vec4<f32>,
    @location(7) @interpolate(flat) edge: vec4<f32>,
    @location(8) @interpolate(flat) glow: vec4<f32>,
    @location(9) @interpolate(flat) glow_geometry: vec4<f32>,
}
@vertex fn shape_vertex(input: ShapeInput, @builtin(vertex_index) index: u32) -> ShapeOutput {
    let corners = array<vec2<f32>, 6>(vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(0.,1.),vec2(1.,0.),vec2(1.,1.));
    let point = mix(input.rect.xy, input.rect.zw, corners[index]);
    return ShapeOutput(vec4(point.x / screen.size.x * 2. - 1., 1. - point.y / screen.size.y * 2., 0., 1.), input.clip, input.bounds, input.corners, input.fill, input.fill_to, input.gradient, input.options, input.edge, input.glow, input.glow_geometry);
}
// The signed distance from `p` to the box `bounds` with its four corners,
// clockwise from the top left: a positive size rounds a corner, a negative
// one cuts it. A corner reaches at most half the box's shorter side.
fn box_distance(bounds: vec4<f32>, corners: vec4<f32>, p: vec2<f32>) -> f32 {
    let half = max(bounds.zw - bounds.xy, vec2(0.)) / 2.;
    let local = p - (bounds.xy + half);
    var corner = corners.x;
    if local.x >= 0. && local.y < 0. { corner = corners.y; }
    else if local.x >= 0. && local.y >= 0. { corner = corners.z; }
    else if local.x < 0. && local.y >= 0. { corner = corners.w; }
    let outside = abs(local) - half;
    let square = length(max(outside, vec2(0.))) + min(max(outside.x, outside.y), 0.);
    let reach = min(half.x, half.y);
    if corner > 0. {
        let radius = min(corner, reach);
        let inner = outside + vec2(radius);
        return length(max(inner, vec2(0.))) + min(max(inner.x, inner.y), 0.) - radius;
    }
    if corner < -65536. {
        let scoop = min(-(corner + 65536.), reach);
        if outside.x <= 0. && outside.y <= 0. {
            return max(square, scoop - length(outside));
        }
        if outside.x <= -scoop || outside.y <= -scoop {
            return square;
        }
        return min(
            length(vec2(outside.x + scoop, outside.y)),
            length(vec2(outside.x, outside.y + scoop)),
        );
    }
    if corner < 0. {
        let cut = min(-corner, reach);
        return max(square, (outside.x + outside.y + cut) / sqrt(2.));
    }
    return square;
}
fn shape_coverage(distance: f32) -> f32 {
    return clamp(.5 - distance, 0., 1.);
}
@fragment fn shape_fragment(input: ShapeOutput) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < input.clip.xy) || any(p >= input.clip.zw) { discard; }
    let size = max(input.bounds.zw - input.bounds.xy, vec2(1e-30));
    let across = (p - input.bounds.xy) / size;
    var fill = input.fill;
    if input.options.x == 1. {
        let along = input.gradient.zw - input.gradient.xy;
        let length2 = dot(along, along);
        var fraction = 0.;
        if length2 > 0. { fraction = dot(across - input.gradient.xy, along) / length2; }
        fill = mix(input.fill, input.fill_to, clamp(fraction, 0., 1.));
    } else if input.options.x == 2. {
        var fraction = 1.;
        if input.gradient.z > 0. { fraction = length(across - input.gradient.xy) / input.gradient.z; }
        fill = mix(input.fill, input.fill_to, clamp(fraction, 0., 1.));
    }
    let outline = box_distance(input.bounds, input.corners, p);
    let body = shape_coverage(outline);
    var inner = body;
    if input.options.y > 0. { inner = shape_coverage(outline + input.options.y); }
    let fill_share = fill.a * inner;
    let edge_share = input.edge.a * max(body - inner, 0.);
    var drawn = vec4(fill.rgb * fill_share + input.edge.rgb * edge_share, fill_share + edge_share);
    if input.glow.a > 0. {
        let moved = p - input.glow_geometry.xy;
        let outside = max(box_distance(input.bounds, input.corners, moved) - input.glow_geometry.w, 0.);
        let deviation = max(input.glow_geometry.z, 1.) / 3.;
        let shown = input.glow.a * exp(-.5 * (outside / deviation) * (outside / deviation));
        let under = 1. - drawn.a;
        drawn = vec4(drawn.rgb + input.glow.rgb * shown * under, drawn.a + shown * under);
    }
    if drawn.a <= 0. { discard; }
    return vec4(drawn.rgb / drawn.a, min(drawn.a, 1.));
}
