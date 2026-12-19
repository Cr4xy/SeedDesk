// Wipe: the window uncovered from one edge, its front shaded as a sheet
// rolling out and lit in the edge colour. `window_progress` is how far the
// front has travelled: 0 nothing shown, 1 the whole window.
vec4 seeddesk_window_effect(vec2 point, vec4 colour) {
    float direction = window_parameters[0].x;
    vec3 edge = window_parameters[0].yzw;
    float glow = window_parameters[1].x;
    float width = window_parameters[1].y;
    float shade = window_parameters[1].z;
    float along = point.y;
    float extent = window_size.y;
    if (direction > 2.5) {
        along = 1.0 - point.x;
        extent = window_size.x;
    } else if (direction > 1.5) {
        along = point.x;
        extent = window_size.x;
    } else if (direction > 0.5) {
        along = 1.0 - point.y;
    }
    float behind = (window_progress - along) * extent;
    if (behind < 0.0) {
        return vec4(0.0);
    }
    if (behind >= width) {
        return colour;
    }
    float t = behind / width;
    vec3 own = colour.rgb * (1.0 - shade * (1.0 - t));
    float lit = glow * (1.0 - t) * (1.0 - t);
    return vec4(mix(own, edge * colour.a, lit), colour.a);
}
