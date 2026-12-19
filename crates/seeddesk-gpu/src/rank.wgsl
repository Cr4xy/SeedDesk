@vertex fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[index], 0.0, 1.0);
}
@fragment fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    var value = position.xy * 0.001;
    for (var step = 0u; step < 64u; step++) {
        value = fract(value.yx * vec2(1.713, 1.927) + vec2(0.137, 0.193));
    }
    return vec4(value, value.x * value.y, 0.75);
}
