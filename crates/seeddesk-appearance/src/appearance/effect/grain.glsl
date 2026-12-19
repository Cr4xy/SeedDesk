// Film grain: each cell of size by size device pixels lightened or
// darkened by up to strength, drawn anew speed times a second.
//
// The noise is whole-number arithmetic every intermediate of which stays
// below 2^20, so every float renderer computes the same grain exactly and
// the CPU evaluator beside this file matches it pixel for pixel.
float ${fn}_noise(vec2 cell, float frame) {
    float a = seeddesk_mod(cell.x, 1021.0);
    float b = seeddesk_mod(cell.y, 1019.0);
    float g = seeddesk_mod(frame, 1013.0);
    a = seeddesk_mod(a * a + b + 17.0, 1009.0);
    b = seeddesk_mod(b * b + a + 29.0, 1013.0);
    float v = seeddesk_mod(a * b + g * 7.0, 1021.0);
    v = seeddesk_mod(v * v + a + b, 1019.0);
    v = seeddesk_mod(v * v + g, 1009.0);
    return v / 1008.0;
}
vec4 ${fn}(vec2 uv, vec4 colour) {
    vec2 cell = floor(uv * output_size / ${size});
    float frame = floor(${time} * ${speed});
    float grain = (${fn}_noise(cell, frame) - 0.5) * 2.0 * ${strength};
    return vec4(colour.rgb + grain, colour.a);
}
