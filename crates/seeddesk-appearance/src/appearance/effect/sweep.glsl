// A sweep: a soft band of colour, width of the screen's diagonal
// wide, crossing it from the top left to the bottom right once every
// period seconds and laying strength of its light where it passes.
vec4 ${fn}(vec2 uv, vec4 colour) {
    vec2 point = uv * output_size;
    float along = (point.x + point.y) / (output_size.x + output_size.y);
    float travel = fract(${time} / ${period}) * (1.0 + 2.0 * ${width}) - ${width};
    float band = 1.0 - smoothstep(0.0, ${width}, abs(along - travel));
    return vec4(mix(colour.rgb, ${colour}, ${strength} * band), colour.a);
}
