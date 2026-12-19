// A desk by a window. By day the window's light lies across it as a soft
// slanted pool of four panes, travelling from right to left and stretching
// as the sun sinks; after dark a lamp's warm pool lights one corner. While
// it rains, drops running down the glass streak the window's light. Fine
// fibres of the paper stay put.
vec3 ${fn}(vec2 uv) {
    vec2 px = uv * output_size;
    float t = ${time};
    float aspect = output_size.x / output_size.y;
    vec3 c = ${base};
    float sun = clamp((${day} - 0.25) / 0.583, 0.0, 1.0);
    float height = sin(3.1415927 * sun);
    float daylight = smoothstep(0.0, 0.2, height) * (1.0 - 0.45 * ${rain});
    float across = mix(0.82, 0.18, sun);
    float slant = (sun - 0.5) * 0.9;
    float width = 0.22 + 0.22 * (1.0 - height);
    vec2 local = vec2((uv.x - across - slant * (uv.y - 0.5)) / width, (uv.y - 0.5) / 0.64);
    float soft = 0.03 + 0.05 * (1.0 - height);
    float inside = (1.0 - smoothstep(0.5 - soft, 0.5 + soft, abs(local.x)))
        * (1.0 - smoothstep(0.5 - soft, 0.5 + soft, abs(local.y)));
    float bar = max(1.0 - smoothstep(0.02, 0.02 + soft * 0.6, abs(local.x)),
        1.0 - smoothstep(0.02, 0.02 + soft * 0.6, abs(local.y)));
    float light = inside * (1.0 - 0.85 * bar);
    float column = floor(px.x / 7.0);
    vec2 key = vec2(column, floor(column / 64.0) + 3.0);
    float lane = seeddesk_hash(key);
    if (lane < 0.4) {
        float s = fract(uv.y * 1.3 - t * (0.08 + 0.12 * lane) + lane * 5.0);
        float drop = smoothstep(0.0, 0.03, s) * (1.0 - smoothstep(0.03, 0.25, s));
        light = light * (1.0 - ${rain} * ${streaks} * drop);
    }
    c = c * (1.0 - ${shade} * 0.3 * daylight * (1.0 - light));
    c = mix(c, ${light}, ${strength} * light * daylight);
    float lamp_on = 1.0 - smoothstep(0.0, 0.2, height);
    vec2 from_lamp = vec2((uv.x - 0.88) * aspect, uv.y - 0.9);
    float pool = 1.0 - smoothstep(0.0, 1.1, length(from_lamp));
    c = c * (1.0 - ${shade} * lamp_on * (1.0 - pool));
    c = mix(c, ${lamp}, ${strength} * pool * pool * lamp_on);
    float fibre = seeddesk_hash(floor(px / 2.0)) - 0.5;
    return c * (1.0 + ${grain} * fibre);
}
