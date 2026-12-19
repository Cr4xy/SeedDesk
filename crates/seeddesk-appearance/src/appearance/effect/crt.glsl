// A curved glass that glows: the screen bulges by curvature like a
// tube's face, its corners going dark, and every pixel takes glow of the
// light around it.
//
// The bulge shrinks the middle rather than cropping the edges, so every
// pixel the desktop drew is still on the screen.
vec2 ${fn}_bulge(vec2 uv) {
    vec2 centred = uv * 2.0 - 1.0;
    centred *= (1.0 + ${curvature} * dot(centred, centred)) / (1.0 + ${curvature});
    return centred * 0.5 + 0.5;
}
vec4 ${fn}(vec2 uv) {
    vec2 at = ${fn}_bulge(uv);
    vec2 beyond = max(abs(at - 0.5) - 0.5, 0.0) * output_size;
    float shown = clamp(1.0 - length(beyond), 0.0, 1.0);
    vec2 inside = clamp(at, 0.5 / output_size, 1.0 - 0.5 / output_size);
    vec2 reach = 1.5 / output_size;
    vec4 colour = ${prev}(inside);
    vec4 around = (${prev}(inside + vec2(reach.x, 0.0)) + ${prev}(inside - vec2(reach.x, 0.0))
        + ${prev}(inside + vec2(0.0, reach.y)) + ${prev}(inside - vec2(0.0, reach.y))) * 0.25;
    return vec4((colour.rgb + ${glow} * around.rgb * around.rgb) * shown, colour.a);
}
