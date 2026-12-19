// Match lagoon.rs and the renderer's WGSL pass.
vec3 ${fn}(vec2 uv) {
    float u = uv.x;
    float y = uv.y;
    float aspect = output_size.x / output_size.y;
    float x = (u - 0.618) * aspect;
    float radius = 0.178 * min(aspect, 1.0);
    float pixel = 1.0 / output_size.y;
    vec3 base = ${base};
    vec3 sky = ${sky};
    vec3 haze = ${haze};
    vec3 sun = ${sun};
    float depth = y - 0.61;
    if (depth > 0.0) {
        float t = ${time} * ${speed};
        float row = depth * 270.0 / (1.0 + 3.0 * depth);
        float wave = seeddesk_noise(vec2(x * 16.0 + sin(t * 0.63 + row) * 0.45, row));
        float crest = seeddesk_noise(vec2(x * 29.0 - 1.2 * wave, row * 2.3 + 0.24 * sin(t + x)));
        float reach = abs(x + (wave - 0.5) * (0.09 + depth)) / radius;
        float shine = 1.0 - smoothstep(0.04, 1.0 + depth, reach);
        float band = smoothstep(0.44, 0.68, crest * 0.65 + wave * 0.35);
        vec3 water = mix(sky, base, smoothstep(0.0, 0.42, depth) * 0.85);
        water = mix(water, haze, (0.08 + 0.24 * wave + 0.37 * shine) * (1.0 - 2.0 * depth));
        return mix(water, sun, shine * (0.18 + 0.82 * band) * (1.0 - 1.6 * depth));
    }

    float dy = y - (0.55 - radius * 0.84);
    float distance = length(vec2(x, dy));
    vec3 colour = mix(base, sky, smoothstep(0.0, 0.42, y));
    colour = mix(colour, haze, smoothstep(0.23, 0.62, y));
    colour = mix(colour, sun, 0.32 * (1.0 - smoothstep(radius, radius * 2.35, distance)));
    vec2 cell = uv * output_size / 54.0;
    vec2 key = floor(cell);
    float light = seeddesk_hash(key);
    if (light > 0.61) {
        float sx = fract(cell.x) - 0.2 - 0.6 * seeddesk_hash(key + vec2(3.0, 0.0));
        float sy = fract(cell.y) - 0.2 - 0.6 * seeddesk_hash(key + vec2(0.0, 1.0));
        float d = length(vec2(sx, sy));
        float core = 1.0 - smoothstep(0.0, 0.036, d);
        float halo = 0.16 * (1.0 - smoothstep(0.0, 0.115, d));
        float star = max(core, halo);
        if (light > 0.95) {
            float ray = min(abs(sx), abs(sy)) + 0.13 * d;
            star = max(star, 1.0 - smoothstep(0.0, 0.023, ray));
        }
        colour = mix(colour, vec3(1.0, 0.82, 0.71), star * light * (1.0 - smoothstep(0.16, 0.44, y)));
    }
    float ring = 1.0 - smoothstep(0.0, pixel * 1.6, abs(distance - 1.22 * radius));
    colour = mix(colour, sun, ring * 0.88);
    float v = dy / radius;
    float slit = -0.05 + 0.29 * smoothstep(-0.35, 0.85, v);
    float stripe = smoothstep(slit, slit + 0.045, abs(fract(v * 6.0) - 0.5));
    float disc = 1.0 - smoothstep(radius - pixel, radius + pixel, distance);
    vec3 ink = mix(sun, haze, 0.96 * smoothstep(-0.94, 0.91, v));
    colour = mix(colour, ink, disc * stripe);

    if (y + pixel < 0.18) {
        return colour;
    }
    for (int i = 0; i < 3; i++) {
        float k = float(i);
        float gap = abs(u - 0.618 + 0.07 * (k - 1.0));
        float ridge = seeddesk_noise(vec2(u * (9.0 + k * 3.0), k * 8.0))
            + 0.24 * seeddesk_noise(vec2(u * 43.0, k + 3.0));
        float shore = 0.57 + k * 0.055 - (0.23 + ridge * 0.35) * min(gap, 0.48) - 0.053 * ridge;
        vec3 land = mix(sky, base, 0.23 + k * 0.38);
        float mist = 0.59 * (1.0 - k * 0.5) * smoothstep(shore, 0.68, y);
        colour = mix(colour, mix(land, haze, mist), smoothstep(shore - pixel, shore + pixel, y));
    }
    return colour;
}
