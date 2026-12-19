// Burn: the window eaten by a ragged front, as paper burns, whose rim glows
// as embers and then scorches before the window's own colours return.
// `window_progress` is how much of the window is still there: 1 untouched,
// 0 burned away.
//
// With every fire parameter at nothing the front climbs from the bottom up,
// as it always has. `spread` bends it into a ring growing from `origin`
// (where the person asked the window to close); `brown` toasts the paper
// ahead of it; `flame` lights the rim white-hot, flickers the front, leaves
// crumbling char with glowing veins behind it and draws flame tongues in the
// overlay, past the window's own edges; `smoke` rises above them, `shimmer`
// makes the paper ahead of the fire waver in the heat, and `ash` sends sparks
// up and flakes of ash down. Everything that moves by itself moves at most
// two and a half times a second at any point.
//
// The noise is whole-number arithmetic every intermediate of which stays
// below 2^20, so every float renderer computes the same lattice and the CPU
// evaluator beside this file follows it.
float seeddesk_window_hash(vec2 cell) {
    float a = seeddesk_mod(cell.x, 1021.0);
    float b = seeddesk_mod(cell.y, 1019.0);
    a = seeddesk_mod(a * a + b + 17.0, 1009.0);
    b = seeddesk_mod(b * b + a + 29.0, 1013.0);
    float v = seeddesk_mod(a * b, 1021.0);
    v = seeddesk_mod(v * v + a + b, 1019.0);
    v = seeddesk_mod(v * v, 1009.0);
    return v / 1008.0;
}
float seeddesk_window_noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = p - i;
    vec2 u = f * f * (3.0 - 2.0 * f);
    float a = seeddesk_window_hash(i);
    float b = seeddesk_window_hash(i + vec2(1.0, 0.0));
    float c = seeddesk_window_hash(i + vec2(0.0, 1.0));
    float d = seeddesk_window_hash(i + vec2(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}
// How early the fire reaches a pixel, from 0 to 1, before the noise: from
// the bottom up, bent toward a ring around the origin by `spread`.
float seeddesk_burn_base(vec2 point, vec2 pixel) {
    float spread = window_parameters[2].x;
    float rising = 1.0 - clamp(point.y, 0.0, 1.0);
    if (spread <= 0.0) {
        return rising;
    }
    vec2 origin = window_parameters[3].zw * window_size;
    float reach = max(length(max(origin, window_size - origin)), 1.0);
    return mix(rising, length(pixel - origin) / reach, spread);
}
// How early the fire reaches a pixel, ragged; `n` is the noise it is
// ragged by.
float seeddesk_burn_field(vec2 point, vec2 pixel, out float n) {
    float grain = window_parameters[1].w;
    float flame = window_parameters[2].y;
    n = seeddesk_window_noise(pixel / grain) * 0.65
        + seeddesk_window_noise(pixel / (grain * 0.35) + 31.0) * 0.35;
    // A ring centres its noise, so the fire catches where it starts at once.
    float d = seeddesk_burn_base(point, pixel) * 0.6 + n * 0.4 - 0.2 * window_parameters[2].x;
    if (flame > 0.0) {
        float flicker = seeddesk_window_noise(
            pixel / (grain * 0.5) + vec2(77.0, 77.0 + window_time * 2.5));
        d += (flicker - 0.5) * 0.04 * flame;
    }
    return d;
}
// Where the front stands in the field: everything the field puts before it
// is burned.
// It starts just far enough back that the toasting ahead of it touches
// nothing at the start, and ends just far enough on that the char behind it
// is gone at the end.
float seeddesk_burn_front() {
    float edge = window_parameters[1].z;
    float spread = window_parameters[2].x;
    float flame = window_parameters[2].y;
    float lead = edge * (1.0 + 1.5 * window_parameters[3].y) + 0.2 * spread + 0.021 * flame;
    float beyond = 0.03 * flame + 0.5 * flame * edge - 0.2 * spread;
    return (1.0 - window_progress) * (1.0 + lead + 0.01 + beyond) - lead;
}
// The least the field can be at a pixel, by its base alone.
float seeddesk_burn_least(vec2 point, vec2 pixel) {
    return seeddesk_burn_base(point, pixel) * 0.6 - 0.02 * window_parameters[2].y
        - 0.2 * window_parameters[2].x - 0.001;
}
vec4 seeddesk_window_effect(vec2 point, vec4 colour) {
    vec3 ember = window_parameters[0].xyz;
    vec3 scorch = vec3(window_parameters[0].w, window_parameters[1].x, window_parameters[1].y);
    float edge = window_parameters[1].z;
    float flame = window_parameters[2].y;
    float shimmer = window_parameters[2].w;
    float brown = window_parameters[3].y;
    vec2 pixel = point * window_size;
    float front = seeddesk_burn_front();
    // In units of the rim's depth: how far the paper toasts ahead of the
    // rim, how far char crumbles behind it, and how far the heat wavers.
    float band = 1.5 * brown;
    float behind = 0.5 * flame;
    float haze = shimmer > 0.0 ? 2.5 : 0.0;
    // The field lies between the base and the base with all the noise, so
    // a pixel far from the front is settled without any.
    float least = seeddesk_burn_least(point, pixel);
    if ((least + 0.402 + 0.04 * flame - front) / edge < -behind) {
        return vec4(0.0);
    }
    if ((least - front) / edge >= 1.0 + band + haze) {
        return colour;
    }
    float n;
    float d = seeddesk_burn_field(point, pixel, n);
    float e = (d - front) / edge;
    if (e < -behind) {
        return vec4(0.0);
    }
    if (e >= 1.0 + band + haze) {
        return colour;
    }
    vec4 seen = colour;
    if (shimmer > 0.0) {
        float heat = (1.0 - smoothstep(1.0 + band * 0.5, 1.0 + band + haze, e))
            * smoothstep(0.0, 0.6, e) * min((1.0 - window_progress) * 8.0, 1.0);
        if (heat > 0.0) {
            vec2 wave = vec2(
                seeddesk_window_noise(pixel / 11.0 + vec2(0.0, window_time * 2.0)),
                seeddesk_window_noise(pixel / 11.0 + vec2(53.0, window_time * 2.0))) - 0.5;
            seen = seeddesk_window_sample(point + wave * (2.0 * shimmer * heat) / window_size);
        }
    }
    if (e >= 1.0 + band) {
        return seen;
    }
    float alpha = seen.a;
    vec3 own = alpha > 0.0 ? seen.rgb / alpha : vec3(0.0);
    if (brown > 0.0) {
        float toward = e < 1.0 ? 1.0 : 1.0 - (e - 1.0) / band;
        float amount = clamp(brown * toward * toward * (0.75 + 0.5 * n * n), 0.0, 1.0);
        own = mix(own, own * vec3(0.86, 0.66, 0.44), amount);
        own = mix(own, scorch, amount * amount * 0.45);
    }
    if (e >= 1.0) {
        return vec4(own * alpha, alpha);
    }
    vec3 hot = mix(ember, vec3(1.0, 0.85, 0.45), flame * 0.6);
    if (e >= 0.0) {
        vec3 glow = mix(ember, scorch, smoothstep(0.0, 0.55, e));
        if (flame > 0.0) {
            glow = mix(glow, hot, 1.0 - smoothstep(0.0, 0.14, e));
            float speck = seeddesk_window_hash(floor(pixel / 2.0) + 401.0);
            float twinkle = 0.55 + 0.45 * sin(window_time * 12.566 + speck * 40.0);
            float specks = step(0.9, speck) * smoothstep(0.08, 0.2, e)
                * (1.0 - smoothstep(0.15, 0.7, e)) * twinkle * flame;
            glow = mix(glow, ember, specks);
        }
        vec3 shown = mix(glow, own, smoothstep(0.55, 1.0, e));
        return vec4(shown * alpha, alpha);
    }
    // Behind the front: char that crumbles away, veined with embers.
    float t = -e / behind;
    if (seeddesk_window_hash(floor(pixel / 3.0) + 811.0) < t) {
        return vec4(0.0);
    }
    float vein = pow(1.0 - abs(fract(n * 9.0) * 2.0 - 1.0), 6.0);
    vec3 shown = mix(hot, scorch * 0.35, smoothstep(0.0, 0.35, t));
    shown = mix(shown, ember, vein * (1.0 - t) * 0.85);
    return vec4(shown * alpha, alpha);
}
vec4 seeddesk_burn_over(vec4 front, vec4 back) {
    return front + back * (1.0 - front.a);
}
// What the fire draws in front of the window and past its edges: flame
// tongues licking up from the front, smoke above them, sparks rising
// through the smoke and flakes of ash drifting down where it has burned.
vec4 seeddesk_window_overlay(vec2 point) {
    vec3 ember = window_parameters[0].xyz;
    vec3 scorch = vec3(window_parameters[0].w, window_parameters[1].x, window_parameters[1].y);
    float edge = window_parameters[1].z;
    float flame = window_parameters[2].y;
    float smoke = window_parameters[2].z;
    float ash = window_parameters[3].x;
    if (flame <= 0.0 && smoke <= 0.0 && ash <= 0.0) {
        return vec4(0.0);
    }
    vec2 pixel = point * window_size;
    float front = seeddesk_burn_front();
    float height = 96.0 * flame + 24.0;
    vec4 shown = vec4(0.0);
    // Where the fire stands, roughly, below this point: what smoke, sparks
    // and ash follow.
    float s = seeddesk_window_noise(vec2(pixel.x / 40.0, pixel.y / 40.0 + window_time * 1.0));
    vec2 below = pixel + vec2((s - 0.5) * 30.0, height * (0.8 + 1.0 * s));
    float near = 0.0;
    float burned = 0.0;
    if (below.x >= 0.0 && below.y >= 0.0 && below.x <= window_size.x && below.y <= window_size.y) {
        float rough = (seeddesk_burn_least(below / window_size, below) + 0.201 - front) / edge;
        near = smoothstep(-2.0, 0.0, rough) * (1.0 - smoothstep(0.0, 2.0, rough))
            * smoothstep(0.0, 40.0, below.y);
    }
    if (pixel.x >= 0.0 && pixel.y >= 0.0 && pixel.x <= window_size.x && pixel.y <= window_size.y) {
        float here = (seeddesk_burn_least(point, pixel) + 0.201 - front) / edge;
        burned = 1.0 - smoothstep(-3.0, -0.5, here);
    }
    if (smoke > 0.0) {
        float puff = smoke * 0.55 * near * (0.4 + 0.6 * s);
        vec3 grey = mix(scorch, vec3(0.42, 0.40, 0.38), 0.7);
        shown = seeddesk_burn_over(vec4(grey * puff, puff), shown);
    }
    if (ash > 0.0) {
        vec2 drift = pixel - vec2(sin(window_time * 2.0 + pixel.y / 37.0) * 6.0, window_time * 40.0);
        vec2 cell = floor(drift / 22.0);
        float h = seeddesk_window_hash(cell + 613.0);
        vec2 at = (cell + 0.2 + 0.6 * vec2(fract(h * 13.0), fract(h * 29.0))) * 22.0;
        vec2 off = abs(drift - at);
        float flake = step(1.0 - 0.3 * ash, h) * step(off.x, 1.5) * step(off.y, 1.0) * burned
            * min(window_progress * 6.0, 1.0);
        vec3 flakes = mix(scorch * 0.5, vec3(0.55, 0.53, 0.50), fract(h * 7.0));
        shown = seeddesk_burn_over(vec4(flakes * flake * 0.85, flake * 0.85), shown);
    }
    if (flame > 0.0) {
        float lick = seeddesk_window_noise(vec2(pixel.x / 13.0, pixel.y / 30.0 + window_time * 2.4)) * 0.7
            + seeddesk_window_noise(vec2(pixel.x / 7.0 + 19.0, pixel.y / 16.0 + window_time * 2.4)) * 0.3;
        float heat = 0.0;
        for (int k = 0; k < 3; k++) {
            float rise = height * lick * float(k) * 0.5;
            vec2 q = pixel + vec2(0.0, rise);
            if (q.x < 0.0 || q.y < 0.0 || q.x > window_size.x || q.y > window_size.y) {
                continue;
            }
            float least = seeddesk_burn_least(q / window_size, q);
            if ((least + 0.402 + 0.04 * flame - front) / edge < -0.6 || (least - front) / edge > 0.5) {
                continue;
            }
            float n;
            float e = (seeddesk_burn_field(q / window_size, q, n) - front) / edge;
            float source = smoothstep(-0.35, 0.0, e) * (1.0 - smoothstep(0.02, 0.25, e));
            heat = max(heat, source * (1.0 - 0.75 * rise / height));
        }
        float body = smoothstep(0.3, 0.75, heat * (0.45 + 0.9 * lick));
        vec3 fire = mix(ember * vec3(0.85, 0.3, 0.1), ember, smoothstep(0.2, 0.55, body));
        fire = mix(fire, vec3(1.0, 0.78, 0.3), smoothstep(0.6, 0.9, body));
        fire = mix(fire, vec3(1.0, 0.95, 0.8), smoothstep(0.97, 1.0, body));
        float glow = min(body * 1.6, 1.0) * min(flame * 1.1, 1.0) * 0.95;
        shown = seeddesk_burn_over(vec4(fire * glow, glow), shown);
    }
    if (ash > 0.0) {
        vec2 drift = vec2(pixel.x + sin(window_time * 2.5 + pixel.y / 23.0) * 4.0, pixel.y + window_time * 110.0);
        vec2 cell = floor(drift / 18.0);
        float h = seeddesk_window_hash(cell + 211.0);
        vec2 at = (cell + 0.2 + 0.6 * vec2(fract(h * 13.0), fract(h * 29.0))) * 18.0;
        float spark = step(1.0 - 0.25 * ash, h) * (1.0 - smoothstep(0.8, 2.0, length(drift - at))) * near;
        vec3 sparks = mix(ember, vec3(1.0, 0.95, 0.78), 0.5);
        shown = seeddesk_burn_over(vec4(sparks * spark, spark), shown);
    }
    return shown;
}
