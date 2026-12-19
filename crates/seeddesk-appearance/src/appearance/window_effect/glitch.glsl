// Glitch: the window arriving block by block, each block at a moment of its
// own, some of them flashing in swapped channels and the tint as they land.
// `window_progress` is how far it stands: 0 nothing, 1 the window as it is.
vec4 seeddesk_window_effect(vec2 point, vec4 colour) {
    vec2 block = window_parameters[0].xy;
    vec3 tint = vec3(window_parameters[0].z, window_parameters[0].w, window_parameters[1].x);
    float jitter = window_parameters[1].y;
    vec2 cell = floor(point * window_size / block);
    float since = window_progress - seeddesk_window_cell(cell) * 0.85;
    if (since <= 0.0) {
        return vec4(0.0);
    }
    float fresh = since < 0.15 ? 1.0 - since / 0.15 : 0.0;
    if (seeddesk_window_cell(cell + vec2(57.0, 113.0)) >= jitter) {
        fresh = 0.0;
    }
    if (fresh <= 0.0) {
        return colour;
    }
    vec3 own = colour.a > 0.0 ? colour.rgb / colour.a : vec3(0.0);
    vec3 shown = mix(own, mix(own.gbr, tint, 0.5), fresh);
    return vec4(shown * colour.a, colour.a);
}
