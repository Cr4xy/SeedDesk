// Prism: the window fracturing into leaded stained-glass Voronoi shards with
// optical RGB chromatic dispersion, dark lead cames and sparkling gilded bevels.
// `window_progress` is how much of the window stands whole: 1 untouched,
// 0 shattered away.
//
// `sapphire`, `ruby` and `gold` derive all five cathedral jewel tints
// (sapphire, amethyst, emerald-teal, ruby and gold). `shard` sets the Voronoi
// cell pitch in logical pixels, `dispersion` sets the RGB chromatic shift,
// `lead` sets the dark leaded-came width between shards, `glint` lights bevel
// sparkles and flying diamond crystal shards in the overlay past the edges,
// and `spread` bends the shatter front into a radial wave from `origin`
// (the close button on close, or the window centre when none was given).
float seeddesk_prism_base(vec2 point, vec2 pixel) {
    float spread = window_parameters[3].y;
    float rising = 1.0 - clamp(point.y, 0.0, 1.0);
    if (spread <= 0.0) {
        return rising;
    }
    vec2 raw_origin = window_parameters[3].zw;
    vec2 origin_uv = (raw_origin.x <= 0.0 && raw_origin.y <= 0.0) ? vec2(0.5, 0.5) : raw_origin;
    vec2 origin = origin_uv * window_size;
    float reach = max(length(max(origin, window_size - origin)), 1.0);
    return mix(rising, length(pixel - origin) / reach, spread);
}
vec3 seeddesk_prism_jewel(float idx, vec3 sapphire, vec3 ruby, vec3 gold) {
    vec3 amethyst = mix(sapphire, ruby, 0.52);
    vec3 emerald = mix(sapphire, gold, 0.48);
    float bucket = seeddesk_mod(floor(idx), 5.0);
    if (bucket < 0.5) {
        return sapphire;
    }
    if (bucket < 1.5) {
        return amethyst;
    }
    if (bucket < 2.5) {
        return emerald;
    }
    if (bucket < 3.5) {
        return ruby;
    }
    return gold;
}
float seeddesk_prism_cell_order(vec2 cell, float shard, float ch) {
    vec2 cell_px = (cell + vec2(0.5, 0.5)) * shard;
    vec2 cell_uv = clamp(cell_px / max(window_size, vec2(1.0, 1.0)), vec2(0.0, 0.0), vec2(1.0, 1.0));
    return clamp(seeddesk_prism_base(cell_uv, cell_px) * 0.58 + ch * 0.42, 0.0, 1.0);
}
vec4 seeddesk_window_effect(vec2 point, vec4 colour) {
    if (window_progress >= 1.0) {
        return colour;
    }
    if (window_progress <= 0.0) {
        return vec4(0.0);
    }
    vec3 sapphire = window_parameters[0].xyz;
    vec3 ruby = vec3(window_parameters[0].w, window_parameters[1].x, window_parameters[1].y);
    vec3 gold = vec3(window_parameters[1].z, window_parameters[1].w, window_parameters[2].x);
    float shard = max(window_parameters[2].y, 1.0);
    float dispersion = window_parameters[2].z;
    float lead = max(window_parameters[2].w, 1.0);
    float glint = window_parameters[3].x;
    vec2 pixel = point * window_size;
    vec2 g = pixel / shard;
    vec2 base_cell = floor(g);
    float d1 = 100.0;
    float d2 = 100.0;
    vec2 cell1 = base_cell;
    vec2 cell2 = base_cell;
    vec2 off1 = vec2(0.0);
    for (int oy = -1; oy <= 1; oy++) {
        for (int ox = -1; ox <= 1; ox++) {
            vec2 c = base_cell + vec2(float(ox), float(oy));
            float hx = seeddesk_window_cell(c + vec2(13.0, 7.0));
            float hy = seeddesk_window_cell(c + vec2(41.0, 29.0));
            vec2 site = c + vec2(0.18 + 0.64 * hx, 0.18 + 0.64 * hy);
            vec2 diff = g - site;
            float dist = length(diff);
            if (dist < d1) {
                d2 = d1;
                cell2 = cell1;
                d1 = dist;
                cell1 = c;
                off1 = diff;
            } else if (dist < d2) {
                d2 = dist;
                cell2 = c;
            }
        }
    }
    float edge_px = (d2 - d1) * shard * 0.5;
    float interior = smoothstep(0.0, max(lead * 0.75, 0.75), edge_px);
    float ch1 = seeddesk_window_cell(cell1 + vec2(71.0, 19.0));
    float ch2_a = seeddesk_window_cell(cell1 + vec2(107.0, 53.0));
    float ch1_b = seeddesk_window_cell(cell2 + vec2(71.0, 19.0));
    float order1 = seeddesk_prism_cell_order(cell1, shard, ch1);
    float order2 = seeddesk_prism_cell_order(cell2, shard, ch1_b);
    float order = mix(0.5 * (order1 + order2), order1, interior);
    float band = 0.28;
    float raw = (window_progress * (1.0 + band) - order) / band;
    if (raw <= 0.0) {
        return vec4(0.0);
    }
    float formed = clamp(raw, 0.0, 1.0);
    float presence = smoothstep(0.0, 0.22, formed);
    float settle_cap = 1.0 - smoothstep(0.88, 1.0, window_progress);
    float local_fx = (1.0 - smoothstep(0.32, 1.0, formed)) * settle_cap;
    float veil_fx = (1.0 - window_progress) * settle_cap * 0.58;
    float crystal = clamp(max(local_fx, veil_fx), 0.0, 1.0);
    vec2 tilt = vec2(ch1 - 0.5, ch2_a - 0.5);
    float tlen = max(length(tilt), 0.001);
    vec2 dir = tilt / tlen;
    vec3 own;
    float alpha;
    if (dispersion > 0.0 && crystal * interior > 0.001) {
        vec2 shift = dir * (dispersion * crystal * interior) / max(window_size, vec2(1.0, 1.0));
        vec4 sr = seeddesk_window_sample(point + shift * 1.15);
        vec4 sg = seeddesk_window_sample(point + shift * 0.25);
        vec4 sb = seeddesk_window_sample(point - shift * 0.95);
        alpha = max(sg.a, 0.5 * (sr.a + sb.a));
        own = vec3(
            sr.a > 0.0 ? sr.r / sr.a : 0.0,
            sg.a > 0.0 ? sg.g / sg.a : 0.0,
            sb.a > 0.0 ? sb.b / sb.a : 0.0
        );
    } else {
        alpha = colour.a;
        own = alpha > 0.0 ? colour.rgb / alpha : vec3(0.0);
    }
    vec3 jewel1 = seeddesk_prism_jewel(floor(ch1 * 5.0), sapphire, ruby, gold);
    vec3 jewel2 = seeddesk_prism_jewel(floor(ch1_b * 5.0), sapphire, ruby, gold);
    vec3 jewel = mix(0.5 * (jewel1 + jewel2), jewel1, interior);
    float facet = mix(0.84, 0.68 + 0.32 * clamp(0.5 + 0.75 * dot(off1, dir), 0.0, 1.0), interior);
    vec3 tinted = mix(own, jewel * facet, crystal * 0.62);
    float bevel = exp(-abs(edge_px - lead * 1.35) / max(lead * 0.85, 0.85));
    float tw1 = 0.55 + 0.45 * sin(window_time * 8.0 + ch1 * 31.4159);
    float tw2 = 0.55 + 0.45 * sin(window_time * 8.0 + ch1_b * 31.4159);
    float twinkle = mix(0.5 * (tw1 + tw2), tw1, interior);
    vec3 sheen = mix(gold, vec3(1.0, 0.98, 0.92), 0.45);
    tinted = mix(tinted, sheen, clamp(bevel * crystal * (0.42 + 0.58 * glint) * twinkle, 0.0, 0.85));
    float came = (1.0 - smoothstep(lead * 0.45, lead * 1.15, edge_px)) * smoothstep(0.0, 0.16, crystal);
    float ridge = 1.0 - smoothstep(0.0, lead * 0.42, edge_px);
    vec3 lead_col = mix(vec3(0.04, 0.03, 0.07), gold * 0.38, ridge);
    vec3 shown = mix(tinted, lead_col, came);
    float out_a = clamp(alpha * presence, 0.0, 1.0);
    return vec4(clamp(shown, vec3(0.0), vec3(1.0)) * out_a, out_a);
}
// Flying stained-glass diamond prism shards and prismatic light motes flaring
// outward around the window edges while it crystallises or shatters.
vec4 seeddesk_window_overlay(vec2 point) {
    float glint = window_parameters[3].x;
    if (glint <= 0.0 || window_progress <= 0.0 || window_progress >= 1.0) {
        return vec4(0.0);
    }
    vec2 pixel = point * window_size;
    float side = ceil(20.0 * glint);
    float top_m = ceil(28.0 * glint + 8.0);
    if (pixel.x < -side || pixel.x > window_size.x + side
        || pixel.y < -top_m || pixel.y > window_size.y + side) {
        return vec4(0.0);
    }
    vec3 sapphire = window_parameters[0].xyz;
    vec3 ruby = vec3(window_parameters[0].w, window_parameters[1].x, window_parameters[1].y);
    vec3 gold = vec3(window_parameters[1].z, window_parameters[1].w, window_parameters[2].x);
    float env = sin(clamp(window_progress, 0.0, 1.0) * 3.14159265) * glint;
    float out_x = max(max(-pixel.x, pixel.x - window_size.x), 0.0);
    float out_top = max(-pixel.y, 0.0);
    float out_bot = max(pixel.y - window_size.y, 0.0);
    float m_fade = (1.0 - smoothstep(side * 0.5, side, out_x))
        * (1.0 - smoothstep(top_m * 0.55, top_m, out_top))
        * (1.0 - smoothstep(side * 0.5, side, out_bot));
    vec2 clamped_px = clamp(pixel, vec2(0.0, 0.0), window_size);
    vec2 clamped_uv = clamped_px / max(window_size, vec2(1.0, 1.0));
    float base_w = seeddesk_prism_base(clamped_uv, clamped_px);
    float front = window_progress * 1.28;
    float near_front = 1.0 - smoothstep(0.08, 0.42, abs(base_w - front * 0.78));
    float rim = 1.0 - smoothstep(0.0, 26.0, min(
        min(abs(pixel.x), abs(pixel.x - window_size.x)),
        min(abs(pixel.y), abs(pixel.y - window_size.y))
    ));
    float activity = clamp(max(near_front, rim * 0.85), 0.0, 1.0) * env * m_fade;
    if (activity <= 0.002) {
        return vec4(0.0);
    }
    vec2 drift = pixel + vec2(
        sin(window_time * 2.2 + pixel.y * 0.04) * 5.0,
        window_time * 38.0 + (1.0 - window_progress) * 26.0
    );
    vec2 cell = floor(drift / 22.0);
    float h = seeddesk_window_cell(cell + vec2(311.0, 173.0));
    float h2 = seeddesk_window_cell(cell + vec2(509.0, 227.0));
    float thresh = 1.0 - 0.55 * glint;
    float active_cell = smoothstep(thresh - 0.06, thresh + 0.06, h);
    vec2 centre = (cell + vec2(0.25 + 0.50 * h2, 0.25 + 0.50 * fract(h * 19.0))) * 22.0;
    vec2 d = abs(drift - centre);
    float diamond = d.x * 1.15 + d.y * 0.95;
    float rad = 2.0 + 2.0 * fract(h * 11.0);
    float shard_a = (1.0 - smoothstep(rad - 0.9, rad + 0.9, diamond)) * active_cell * activity;
    float core = 1.0 - smoothstep(0.0, rad * 0.48, diamond);
    vec3 jewel = seeddesk_prism_jewel(floor(h2 * 5.0), sapphire, ruby, gold);
    vec3 col = mix(jewel, mix(gold, vec3(1.0, 0.99, 0.95), 0.65), core * 0.85);
    float a = clamp(shard_a * 0.95, 0.0, 1.0);
    return vec4(col * a, a);
}
