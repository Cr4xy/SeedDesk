// Vitrail cathedral stained glass (match vitrail.rs and the renderer's WGSL pass):
// a twelve-petal Gothic rose window set in leaded diamond-quarry glass, with
// hand-blown glass ripples, sculpted dark lead cames, hour-driven sunbeams and
// twinkling prismatic bevel glints.
vec3 ${fn}(vec2 uv) {
    vec2 px = uv * output_size;
    float t = ${time} * ${speed};
    float aspect = output_size.x / output_size.y;
    float pixel = 1.0 / output_size.y;
    vec3 base = ${base};
    vec3 sapphire = ${sapphire};
    vec3 ruby = ${ruby};
    vec3 emerald = ${emerald};
    vec3 amethyst = mix(sapphire, ruby, 0.52);
    vec3 amber = clamp(
        ruby * vec3(1.05, 0.72, 0.22) + emerald * vec3(0.45, 0.55, 0.08),
        vec3(0.0),
        vec3(1.0)
    );

    float dx = (uv.x - 0.58) * aspect;
    float dy = uv.y - 0.48;
    float r = length(vec2(dx, dy));
    float rose_r = 0.43 * min(aspect, 1.0);
    float inv_rose = 1.0 / max(rose_r, 0.001);
    float rn = r * inv_rose;
    float theta = (r > 0.0001) ? atan(dy, dx) : 0.0;
    float ang01 = fract((theta + 3.14159265) / 6.2831853 + 1.0);

    vec2 gp = vec2(dx, dy) * inv_rose + vec2(20.0, 20.0);
    float ripple = 0.55 * seeddesk_noise(gp * 6.5) + 0.45 * seeddesk_noise(gp * 14.0);

    float lead_w = max(0.0115, pixel * inv_rose * 1.45);
    float came_d = 1.0;
    float colour_idx = 0.0;
    float rose_boost = 0.52;
    float pane_shade = 1.0;

    if (rn < 1.035) {
        rose_boost = 1.0;
        if (rn < 0.165) {
            float s6 = ang01 * 6.0;
            float sec6 = floor(s6);
            float f6 = s6 - sec6;
            float d_rad6 = min(f6, 1.0 - f6) * 1.04719755 * rn;
            came_d = min(abs(rn - 0.165), abs(rn - 0.058));
            if (rn >= 0.058) {
                came_d = min(came_d, d_rad6);
                colour_idx = sec6 * 2.0 + 3.0;
                pane_shade = 0.96;
            } else {
                colour_idx = 4.0;
                pane_shade = 1.08;
            }
        } else if (rn < 0.45) {
            float s12 = ang01 * 12.0;
            float sec12 = floor(s12);
            float f12 = s12 - sec12;
            float tip = abs(f12 - 0.5) * 2.0;
            float arch1 = 0.445 - 0.062 * tip * tip;
            float d_rad12 = min(f12, 1.0 - f12) * 0.52359878 * rn;
            came_d = min(abs(rn - 0.165), abs(rn - 0.45));
            came_d = min(came_d, min(d_rad12, abs(rn - arch1)));
            if (rn < arch1) {
                colour_idx = sec12;
                pane_shade = 0.95;
            } else {
                colour_idx = sec12 + 4.0;
                pane_shade = 0.84;
            }
        } else if (rn < 0.78) {
            float s24_raw = ang01 * 24.0 + 0.5;
            float sec24_unwrapped = floor(s24_raw);
            float f24 = s24_raw - sec24_unwrapped;
            float sec24 = seeddesk_mod(sec24_unwrapped, 24.0);
            float tip = abs(f24 - 0.5) * 2.0;
            float arch2 = 0.775 - 0.068 * tip * tip;
            float mid2 = 0.61 + 0.022 * cos(f24 * 6.2831853);
            float d_rad24 = min(f24, 1.0 - f24) * 0.26179939 * rn;
            came_d = min(abs(rn - 0.45), abs(rn - 0.78));
            came_d = min(came_d, min(d_rad24, min(abs(rn - arch2), abs(rn - mid2))));
            if (rn < mid2) {
                colour_idx = sec24 + 1.0;
                pane_shade = 0.92;
            } else if (rn < arch2) {
                colour_idx = sec24 * 2.0;
                pane_shade = 0.98;
            } else {
                colour_idx = sec24 + 2.0;
                pane_shade = 0.80;
            }
        } else if (rn < 0.992) {
            float s24 = ang01 * 24.0;
            float sec24 = floor(s24);
            float f24 = s24 - sec24;
            float oc_dr = rn - 0.886;
            float oc_da = (f24 - 0.5) * 0.26179939 * 0.886;
            float oc_d = length(vec2(oc_dr, oc_da));
            float d_rad24 = min(f24, 1.0 - f24) * 0.26179939 * rn;
            came_d = min(abs(rn - 0.78), abs(rn - 0.992));
            came_d = min(came_d, abs(oc_d - 0.072));
            if (oc_d < 0.072) {
                colour_idx = sec24 + 3.0;
                pane_shade = 1.02;
            } else {
                came_d = min(came_d, d_rad24);
                colour_idx = 0.0;
                pane_shade = 0.62;
            }
        } else {
            came_d = 0.0;
            colour_idx = 0.0;
            pane_shade = 0.25;
        }
    } else {
        float qscale = 4.2;
        vec2 q = vec2(dx + dy, dx - dy) * inv_rose * qscale + vec2(32.0, 32.0);
        vec2 qcell = floor(q);
        vec2 qf = q - qcell;
        float qedge = min(min(qf.x, 1.0 - qf.x), min(qf.y, 1.0 - qf.y)) / qscale;
        float mullion1 = abs(abs(dx) * inv_rose - 1.18);
        float mullion2 = abs(abs(dx) * inv_rose - 1.72);
        came_d = min(abs(rn - 1.035), min(qedge, min(mullion1, mullion2)));
        float qh = seeddesk_hash(qcell + vec2(7.0, 19.0));
        colour_idx = floor(qh * 5.0);
        float dist_fade = 0.36 + 0.44 * exp(-(rn - 1.035) * 1.15);
        float left_calm = mix(0.68, 1.0, smoothstep(0.05, 0.34, uv.x));
        pane_shade = dist_fade * left_calm * (0.78 + 0.30 * seeddesk_hash(qcell + vec2(29.0, 11.0)));
        rose_boost = 0.38 + 0.32 * exp(-(rn - 1.035) * 1.3);
    }

    float bucket = seeddesk_mod(colour_idx, 5.0);
    vec3 jewel = sapphire;
    if (bucket < 0.5) {
        jewel = sapphire;
    } else if (bucket < 1.5) {
        jewel = amethyst;
    } else if (bucket < 2.5) {
        jewel = emerald;
    } else if (bucket < 3.5) {
        jewel = ruby;
    } else {
        jewel = amber;
    }

    float sun_angle = 0.52 + (${day} - 0.5) * 0.95;
    float beam_axis = dx * cos(sun_angle) + dy * sin(sun_angle);
    float s1 = 0.5 + 0.5 * sin(beam_axis * 7.2 - t * 0.16 + ripple * 1.35);
    float s2 = 0.5 + 0.5 * sin(beam_axis * 13.5 + t * 0.09 - dy * 2.1);
    float s1_sq = s1 * s1;
    float shaft = s1_sq * s1 * (0.65 + 0.35 * s2) * (1.0 - 0.42 * ${rain});

    float gr1 = 0.5 + 0.5 * sin(theta * 12.0 - t * 0.11 + sun_angle * 1.8);
    float gr2 = 0.5 + 0.5 * sin(theta * 6.0 + t * 0.07 - sun_angle * 1.1);
    float god_rays = gr1 * gr1 * (0.55 + 0.45 * gr2)
        * smoothstep(0.06, 0.30, rn)
        * exp(-rn * 0.55)
        * (1.0 - 0.55 * ${rain});
    float combined_shaft = clamp(shaft + god_rays * 0.52, 0.0, 1.0);

    float day_arc = sin(clamp((${day} - 0.18) / 0.64, 0.0, 1.0) * 3.14159265);
    vec3 beam_tint = mix(
        mix(sapphire, amethyst, 0.42),
        mix(amber, vec3(0.95, 0.96, 1.0), 0.45),
        day_arc
    );

    float pane_bevel = smoothstep(lead_w * 0.85, lead_w * 3.4, came_d);
    float rim_catch = exp(-abs(came_d - lead_w * 1.55) / max(lead_w * 0.95, 0.004));

    float glass_amount = ${glow}
        * pane_shade
        * (0.56 + 0.44 * combined_shaft)
        * (0.76 + 0.24 * ripple)
        * (0.62 + 0.38 * pane_bevel);
    vec3 c = mix(base, jewel, clamp(glass_amount, 0.0, 0.72));

    float caustic_lift = ${glow}
        * (0.24 * shaft * rose_boost + 0.22 * god_rays)
        * (0.55 * pane_bevel + 0.45 * rim_catch);
    c = mix(c, beam_tint, clamp(caustic_lift, 0.0, 0.19));

    float came = 1.0 - smoothstep(lead_w * 0.52, lead_w * 1.18, came_d);
    float ridge = 1.0 - smoothstep(0.0, lead_w * 0.40, came_d);
    vec3 lead_col = base * 0.24 + vec3(0.045, 0.055, 0.085) * ridge;
    c = mix(c, lead_col, came * 0.92);

    float gcell = 38.0;
    vec2 gpos = px / gcell;
    vec2 ghome = floor(gpos);
    if (seeddesk_hash(ghome + vec2(37.0, 13.0)) < 0.34) {
        vec2 gat = vec2(
            0.22 + 0.56 * seeddesk_hash(ghome + vec2(11.0, 5.0)),
            0.22 + 0.56 * seeddesk_hash(ghome + vec2(7.0, 23.0))
        );
        float grad = 1.0 + 1.3 * seeddesk_hash(ghome + vec2(29.0, 17.0));
        float gd = length((gpos - ghome - gat) * gcell);
        float gglow = 1.0 - smoothstep(0.0, grad, gd);
        float gphase = 6.2831853 * seeddesk_hash(ghome + vec2(3.0, 41.0));
        float gpace = 0.4 + 0.8 * seeddesk_hash(ghome + vec2(53.0, 11.0));
        float gshine = 0.25 + 0.75 * (0.5 + 0.5 * sin(t * gpace + gphase));
        vec3 glint_col = mix(jewel, vec3(0.95, 0.97, 1.0), 0.65);
        c = mix(c, glint_col, gglow * gshine * (0.20 + 0.80 * rim_catch) * rose_boost * 0.65);
    }

    if (${rain} > 0.5) {
        float col_i = floor(px.x / 9.0);
        float lane = seeddesk_hash(vec2(col_i, floor(col_i / 64.0) + 11.0));
        if (lane < 0.36) {
            float s = fract(uv.y * 1.4 - t * (0.10 + 0.14 * lane) + lane * 7.0);
            float drop = smoothstep(0.0, 0.025, s) * (1.0 - smoothstep(0.025, 0.22, s));
            c = mix(c, vec3(0.75, 0.86, 1.0), drop * 0.14 * (1.0 - came));
        }
    }

    return c;
}
