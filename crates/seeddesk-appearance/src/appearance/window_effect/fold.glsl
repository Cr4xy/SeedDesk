// Fold: the window as a sheet folded like a map, its panels turned toward
// the light and away from it in turn and its creases drawn in the crease
// colour, flattening as it opens. `window_progress` is how flat it lies:
// 0 folded, 1 the window as it is.
vec4 seeddesk_window_effect(vec2 point, vec4 colour) {
    vec2 panels = window_parameters[0].xy;
    float shade = window_parameters[0].z;
    vec3 crease = vec3(window_parameters[0].w, window_parameters[1].x, window_parameters[1].y);
    float folded = 1.0 - window_progress;
    if (folded <= 0.0) {
        return colour;
    }
    vec2 across = clamp(point, 0.0, 1.0) * panels;
    vec2 cell = min(floor(across), panels - 1.0);
    vec2 within = across - cell;
    float facing = seeddesk_mod(cell.x + cell.y, 2.0);
    float slope = facing > 0.5 ? within.x : 1.0 - within.x;
    float dark = shade * folded * (0.35 + 0.65 * slope);
    vec2 span = window_size / panels;
    float near = 1000.0;
    if (cell.x > 0.5) { near = min(near, within.x * span.x); }
    if (cell.x < panels.x - 1.5) { near = min(near, (1.0 - within.x) * span.x); }
    if (cell.y > 0.5) { near = min(near, within.y * span.y); }
    if (cell.y < panels.y - 1.5) { near = min(near, (1.0 - within.y) * span.y); }
    float line = near < 2.0 ? (1.0 - near / 2.0) * folded : 0.0;
    vec3 shown = mix(colour.rgb * (1.0 - dark), crease * colour.a, line * 0.8);
    return vec4(shown, colour.a);
}
