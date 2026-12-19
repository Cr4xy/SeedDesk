// A starfield: three layers of stars drifting sideways, the nearer faster,
// each twinkling at its own slow pace, over a nebula drifting slower still,
// and a grid running toward a glowing horizon across the lower part.
vec3 ${fn}(vec2 uv) {
    vec2 px = uv * output_size;
    float t = ${time};
    vec3 c = ${base};
    vec2 q = vec2(px.x / output_size.y, uv.y) * 2.5;
    float drift = mod(t * 0.004, 64.0);
    float n = 0.6 * seeddesk_noise(q + vec2(drift, 0.0))
        + 0.4 * seeddesk_noise(q * 2.0 - vec2(drift * 2.0, 0.0));
    c = mix(c, ${nebula}, ${nebula_strength} * smoothstep(0.45, 0.9, n));
    for (int i = 0; i < 3; i++) {
        float layer = float(i);
        float cell = 64.0 - 18.0 * layer;
        float speed = ${speed} / (1.0 + layer * 1.5);
        vec2 p = vec2(px.x + mod(t * speed, 64.0 * cell), px.y) / cell;
        vec2 home = floor(p);
        vec2 key = home + vec2(0.0, 97.0 * layer);
        if (seeddesk_hash(key) < ${density}) {
            vec2 at = vec2(0.25 + 0.5 * seeddesk_hash(key + vec2(11.0, 3.0)),
                0.25 + 0.5 * seeddesk_hash(key + vec2(5.0, 17.0)));
            float radius = (1.2 + 1.3 * seeddesk_hash(key + vec2(23.0, 29.0))) * (1.0 - 0.25 * layer);
            float d = length((p - home - at) * cell);
            float glow = 1.0 - smoothstep(0.0, radius, d);
            float phase = 6.2831853 * seeddesk_hash(key + vec2(41.0, 7.0));
            float pace = 0.4 + 0.8 * seeddesk_hash(key + vec2(2.0, 59.0));
            float shine = 1.0 - ${twinkle} * 0.5 * (1.0 + sin(t * pace + phase));
            c = mix(c, ${star}, glow * shine * (1.0 - 0.3 * layer));
        }
    }
    float horizon = 0.7;
    if (uv.y > horizon) {
        float depth = (uv.y - horizon) / (1.0 - horizon);
        float z = 1.0 / max(depth, 0.03);
        float rows = abs(fract(z * 0.6 - t * 0.04) - 0.5);
        float row_width = min(0.9 * z * z / ((1.0 - horizon) * output_size.y), 0.5);
        float across = (uv.x - 0.5) * output_size.x / output_size.y * z * 1.2;
        float columns = abs(fract(across) - 0.5);
        float column_width = min(1.8 * z / output_size.y, 0.5);
        float line = max(1.0 - smoothstep(0.0, row_width, 0.5 - rows),
            1.0 - smoothstep(0.0, column_width, 0.5 - columns));
        c = mix(c, ${star}, ${horizon} * line * smoothstep(0.0, 0.6, depth));
    }
    c = mix(c, ${star}, ${horizon} * 0.35 * exp(-abs(uv.y - horizon) * 60.0));
    return c;
}
