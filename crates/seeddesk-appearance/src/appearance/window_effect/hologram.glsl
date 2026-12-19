// Hologram: the window projected in from the top behind a bright scanning
// edge, crossed by dark interference bands and fringed in the tint at its
// sides until it settles. What it shows is as solid as the window itself. `window_progress` is how far the projection
// stands: 0 nothing, 1 the window as it is.
vec4 seeddesk_window_effect(vec2 point, vec4 colour) {
    vec3 tint = window_parameters[0].xyz;
    float bands = window_parameters[0].w;
    float strength = window_parameters[1].x;
    float edge = window_parameters[1].y;
    float extent = window_size.y;
    float behind = window_progress * (extent + edge) - point.y * extent;
    if (behind <= 0.0) {
        return vec4(0.0);
    }
    float settle = 1.0 - window_progress;
    float band = abs(fract(point.y * extent / bands) * 2.0 - 1.0);
    float k = strength * settle;
    float lit = behind < edge ? 1.0 - behind / edge : 0.0;
    float side = min(point.x, 1.0 - point.x) * window_size.x;
    float fringe = side < 6.0 ? (1.0 - max(side, 0.0) / 6.0) * settle : 0.0;
    float keep = 1.0 - k * band * 0.7;
    float glow = k * 0.35 + lit * 0.9 + fringe * 0.6;
    return vec4(colour.rgb * keep + tint * colour.a * glow, colour.a);
}
