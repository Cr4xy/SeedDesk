// Kintsugi black lacquerware: deep Urushi obsidian crossed by organic
// Voronoi veins of hammered molten gold, subtle bevelled ceramic shards,
// delicate hairline cracks and twinkling maki-e gold dust near the seams.
vec3 ${fn}(vec2 uv) {
    vec2 px = uv * output_size;
    float t = ${time} * ${speed};
    float aspect = output_size.x / output_size.y;
    vec2 p = vec2(uv.x * aspect, uv.y) * ${scale};
    vec3 c = ${base};

    float glaze = 0.6 * seeddesk_noise(p * 0.85 + vec2(4.0, 9.0))
        + 0.4 * seeddesk_noise(p * 1.9 + vec2(17.0, 5.0));
    float rake = 0.5 + 0.5 * sin((uv.x * 1.6 + uv.y * 1.1) * 3.1415927 - t * 0.06);
    float sheen_lift = ${sheen} * (0.45 * glaze + 0.55 * rake * rake);
    c = mix(c, ${amber}, sheen_lift * 0.32);

    vec2 warp = vec2(
        seeddesk_noise(p * 1.85 + vec2(3.1, 7.4)),
        seeddesk_noise(p * 1.85 + vec2(19.3, 11.7))
    ) - vec2(0.5);
    vec2 micro = vec2(
        seeddesk_noise(p * 6.2 + vec2(13.0, 2.0)),
        seeddesk_noise(p * 6.2 + vec2(5.0, 29.0))
    ) - vec2(0.5);
    vec2 q = p + warp * 0.42 + micro * 0.055 + vec2(16.0, 16.0);
    vec2 cell_base = floor(q);
    vec2 frac_q = q - cell_base;

    float md = 8.0;
    vec2 mr = vec2(0.0);
    float shard_id = 0.0;
    for (int oy = 0; oy < 3; oy++) {
        float fy = float(oy) - 1.0;
        for (int ox = 0; ox < 3; ox++) {
            float fx = float(ox) - 1.0;
            vec2 cell = cell_base + vec2(fx, fy);
            vec2 feat = vec2(
                0.18 + 0.64 * seeddesk_hash(cell + vec2(11.0, 3.0)),
                0.18 + 0.64 * seeddesk_hash(cell + vec2(5.0, 17.0))
            );
            vec2 r = vec2(fx, fy) + feat - frac_q;
            float d = dot(r, r);
            if (d < md) {
                md = d;
                mr = r;
                shard_id = seeddesk_hash(cell + vec2(23.0, 31.0));
            }
        }
    }

    float edge = 8.0;
    for (int oy = 0; oy < 3; oy++) {
        float fy = float(oy) - 1.0;
        for (int ox = 0; ox < 3; ox++) {
            float fx = float(ox) - 1.0;
            vec2 cell = cell_base + vec2(fx, fy);
            vec2 feat = vec2(
                0.18 + 0.64 * seeddesk_hash(cell + vec2(11.0, 3.0)),
                0.18 + 0.64 * seeddesk_hash(cell + vec2(5.0, 17.0))
            );
            vec2 r = vec2(fx, fy) + feat - frac_q;
            vec2 diff = r - mr;
            float d2 = dot(diff, diff);
            if (d2 > 0.0001) {
                float dist = dot(0.5 * (mr + r), diff / sqrt(d2));
                edge = min(edge, dist);
            }
        }
    }
    edge = max(edge, 0.0);

    float w = ${vein};
    c = c * (1.0 + (shard_id - 0.5) * 0.22 * smoothstep(0.0, w * 2.0, edge));

    float bevel = 1.0 - smoothstep(w * 0.6, w * 3.4, edge);
    c = c * (1.0 - 0.55 * bevel);

    float collar = 1.0 - smoothstep(w * 0.4, w * 1.95, edge);
    float core = 1.0 - smoothstep(0.0, w * 0.92, edge);
    float halo = exp(-edge / max(w * 2.8, 0.01));

    float hammer = 0.78 + 0.32 * seeddesk_noise(p * 16.0 + vec2(7.0, 19.0));
    float glint_wave = 0.5 + 0.5 * sin(uv.x * 4.2 + uv.y * 2.4 - t * 0.24 + glaze * 2.4);
    float glint2 = glint_wave * glint_wave;
    float glint = glint2 * glint2;
    vec3 bright_gold = mix(${gold}, vec3(1.0, 0.96, 0.84), 0.58 * glint);
    vec3 vein_col = mix(${amber}, bright_gold * hammer, core);

    c = mix(c, ${amber}, 0.28 * halo);
    c = mix(c, vein_col, clamp(collar * 0.82 + core * 0.95, 0.0, 1.0));

    if (shard_id > 0.56) {
        vec2 sp = vec2(p.x * 0.8 - p.y * 0.6, p.x * 0.6 + p.y * 0.8) * 1.75
            + warp * 0.35 + vec2(41.0, 29.0);
        vec2 sb = floor(sp);
        vec2 sf = sp - sb;
        float f1 = 8.0;
        float f2 = 8.0;
        for (int oy = 0; oy < 3; oy++) {
            float fy = float(oy) - 1.0;
            for (int ox = 0; ox < 3; ox++) {
                float fx = float(ox) - 1.0;
                vec2 cell = sb + vec2(fx, fy);
                vec2 r = vec2(fx, fy) + vec2(
                    0.16 + 0.68 * seeddesk_hash(cell + vec2(17.0, 7.0)),
                    0.16 + 0.68 * seeddesk_hash(cell + vec2(29.0, 13.0))
                ) - sf;
                float d = dot(r, r);
                if (d < f1) {
                    f2 = f1;
                    f1 = d;
                } else if (d < f2) {
                    f2 = d;
                }
            }
        }
        float fdiff = sqrt(f2) - sqrt(f1);
        float h_mask = smoothstep(0.56, 0.70, shard_id) * smoothstep(w * 1.1, w * 3.0, edge);
        float hairline = (1.0 - smoothstep(0.0, 0.030, fdiff)) * h_mask * (0.42 + 0.58 * exp(-edge * 2.8));
        c = mix(c, mix(${amber}, bright_gold, 0.55), hairline * 0.48);
    }

    float dcell = 44.0;
    vec2 dp = px / dcell;
    vec2 dhome = floor(dp);
    float near_vein = exp(-edge * 4.5);
    if (seeddesk_hash(dhome + vec2(43.0, 19.0)) < ${dust}) {
        vec2 dat = vec2(
            0.25 + 0.5 * seeddesk_hash(dhome + vec2(11.0, 5.0)),
            0.25 + 0.5 * seeddesk_hash(dhome + vec2(7.0, 23.0))
        );
        float drad = 0.9 + 1.1 * seeddesk_hash(dhome + vec2(29.0, 13.0));
        float dd = length((dp - dhome - dat) * dcell);
        float dglow = 1.0 - smoothstep(0.0, drad, dd);
        float dphase = 6.2831853 * seeddesk_hash(dhome + vec2(3.0, 47.0));
        float dpace = 0.35 + 0.75 * seeddesk_hash(dhome + vec2(53.0, 11.0));
        float dshine = 0.35 + 0.65 * (0.5 + 0.5 * sin(t * dpace + dphase));
        c = mix(c, bright_gold, dglow * dshine * (0.35 + 0.65 * near_vein));
    }
    return c;
}
