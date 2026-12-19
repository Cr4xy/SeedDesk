// Slices: the window cut into horizontal strips, each narrowing to its
// middle on a moment of its own behind a lit end. `window_progress` is how
// much of the window is still there: 1 whole, 0 gone.
vec4 seeddesk_window_effect(vec2 point, vec4 colour) {
    float height = window_parameters[0].x;
    float spread = window_parameters[0].y;
    vec3 glow = vec3(window_parameters[0].z, window_parameters[0].w, window_parameters[1].x);
    float fringe = window_parameters[1].y;
    float row = floor(point.y * window_size.y / height);
    float delay = seeddesk_window_cell(vec2(row, 7.0)) * spread;
    float own = clamp((window_progress - delay) / (1.0 - spread), 0.0, 1.0);
    float half_width = own * 0.5;
    float from = abs(point.x - 0.5);
    if (from > half_width) {
        return vec4(0.0);
    }
    float rim = (half_width - from) * window_size.x;
    if (own >= 1.0 || rim >= fringe) {
        return colour;
    }
    float lit = 1.0 - rim / fringe;
    return vec4(mix(colour.rgb, glow * colour.a, lit), colour.a);
}
