// Materialise: the window gathering out of sparks, grain by grain, each
// grain glowing as it forms. `window_progress` is how far it stands: 0
// nothing, 1 the window as it is.
vec4 seeddesk_window_effect(vec2 point, vec4 colour) {
    vec3 glow = window_parameters[0].xyz;
    float grain = window_parameters[0].w;
    float edge = window_parameters[1].x;
    vec2 pixel = point * window_size;
    float n = seeddesk_window_cell(floor(pixel / grain)) * 0.7
        + seeddesk_window_cell(floor(pixel / max(grain * 0.5, 1.0)) + 91.0) * 0.3;
    float formed = window_progress * (1.0 + edge) - n;
    if (formed <= 0.0) {
        return vec4(0.0);
    }
    if (formed >= edge) {
        return colour;
    }
    float t = formed / edge;
    vec3 own = colour.a > 0.0 ? colour.rgb / colour.a : vec3(0.0);
    return vec4(mix(glow, own, t * t) * colour.a, colour.a);
}
