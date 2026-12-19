// Chromatic aberration: red read from slightly further out and blue from
// slightly further in than green, apart by nothing in the middle of the
// screen and by offset device pixels at its edges.
vec4 ${fn}(vec2 uv) {
    vec2 shift = (uv * 2.0 - 1.0) * ${offset} / output_size;
    vec4 middle = ${prev}(uv);
    return vec4(${prev}(uv + shift).r, middle.g, ${prev}(uv - shift).b, middle.a);
}
