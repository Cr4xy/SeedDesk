// A vignette: the screen shaded toward colour from radius of the way
// out to its corners, reaching strength over softness more.
vec4 ${fn}(vec2 uv, vec4 colour) {
    float out_to_corner = length(uv * 2.0 - 1.0) * 0.70710678;
    float shade = ${strength} * smoothstep(${radius}, ${radius} + ${softness}, out_to_corner);
    return vec4(mix(colour.rgb, ${colour}, shade), colour.a);
}
