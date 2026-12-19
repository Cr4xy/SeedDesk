// A Gothic cathedral archway screen frame: sculpted corner spandrels shaded
// toward shadow, traced with a fine gilded lancet filigree rib.
vec4 ${fn}(vec2 uv, vec4 colour) {
    float cx = abs(uv.x * 2.0 - 1.0);
    float cy = abs(uv.y * 2.0 - 1.0);
    float top_weight = 1.0 - smoothstep(0.0, 0.55, uv.y);
    float corner = (cx * cx) * (cy * cy) * (0.58 + 0.56 * top_weight);
    float edge_d = max(cx, cy);
    float perimeter = smoothstep(1.0 - ${arch} * 0.45, 1.0, edge_d);
    float spandrel_lo = max(0.02, 0.55 - ${arch} * 0.75);
    float spandrel = smoothstep(spandrel_lo, 1.0, corner);
    float shade = ${strength} * clamp(0.45 * perimeter + 0.85 * spandrel, 0.0, 1.0);
    float rib_pos = max(0.08, 0.72 - ${arch} * 0.65);
    float rib = (1.0 - smoothstep(0.0, 0.045, abs(corner - rib_pos))) * smoothstep(0.35, 0.85, edge_d);
    float cusp = 0.5 + 0.5 * cos(6.2831853 * (cx * 3.0 + cy * 3.0));
    float gate = clamp(${strength} * 6.0, 0.0, 1.0);
    float gilt = clamp(${filigree} * gate * (0.30 * rib + 0.06 * spandrel * cusp), 0.0, 0.16);
    vec3 shaded = mix(colour.rgb, ${shadow}, shade);
    return vec4(mix(shaded, ${gold}, gilt), colour.a);
}
