// Scanlines: every row of device pixels darkened by where it stands in a
// period of rows, deepest on the first row of each period. speed rolls
// the rows downward, in pixels a second.
vec4 ${fn}(vec2 uv, vec4 colour) {
    float row = floor(uv.y * output_size.y) + ${time} * ${speed};
    float phase = fract(row / ${period});
    float dip = ${strength} * (0.5 + 0.5 * cos(6.2831853 * phase));
    return vec4(colour.rgb * (1.0 - dip), colour.a);
}
