// A lava lamp spilled over a shag carpet: six warm blobs drifting on slow
// paths, merging and parting, each glowing at its rim; sunbeams slanting
// across the room; the carpet's own pile.
vec3 ${fn}(vec2 uv) {
    vec2 px = uv * output_size;
    float t = ${time} * ${speed};
    float aspect = output_size.x / output_size.y;
    vec2 p = vec2(uv.x * aspect, uv.y);
    float field = 0.0;
    for (int i = 0; i < 6; i++) {
        float k = float(i);
        vec2 centre = vec2(aspect * (0.5 + 0.42 * sin(t * (0.010 + 0.004 * k) + k * 1.7)),
            0.5 + 0.4 * sin(t * (0.016 + 0.003 * k) + k * 2.9));
        vec2 d = p - centre;
        field += ${size} * ${size} / max(dot(d, d), 0.0001);
    }
    vec3 c = ${base};
    float body = smoothstep(0.85, 1.15, field);
    vec3 lava = mix(${glow}, ${blob}, smoothstep(1.0, 3.0, field));
    c = mix(c, ${glow}, 0.22 * smoothstep(0.35, 1.0, field) * (1.0 - body));
    c = mix(c, lava, 0.9 * body);
    float a = uv.x * aspect * 0.7 + uv.y;
    float wave = 0.5 + 0.5 * sin(a * 7.0 + sin(a * 2.3) * 1.6 - t * 0.02);
    float wave2 = wave * wave;
    float wave4 = wave2 * wave2;
    float beam = wave4 * wave4;
    c = c + (vec3(1.0) - c) * ${beams} * beam * (1.0 - 0.6 * uv.y);
    float pile = seeddesk_hash(floor(px / 3.0)) - 0.5;
    return c * (1.0 + ${shag} * pile);
}
