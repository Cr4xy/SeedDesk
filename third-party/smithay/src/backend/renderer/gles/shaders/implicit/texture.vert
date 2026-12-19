#version 100

uniform mat3 matrix;
uniform mat3 tex_matrix;

attribute vec2 vert;
attribute vec4 vert_position;
// SeedDesk patch: how far a texture mesh moves this corner from where the
// quad would put it, and how it shades what the corner carries. Zero, its
// value whenever no mesh is drawn, draws the quad exactly as before.
attribute vec3 vert_deform;

varying vec2 v_coords;
varying float v_shade;

mat2 scale(vec2 scale_vec){
    return mat2(
        scale_vec.x, 0.0,
        0.0, scale_vec.y
    );
}

void main() {
    vec2 vert_transform_translation = vert_position.xy;
    vec2 vert_transform_scale = vert_position.zw;
    vec3 position = vec3(vert * scale(vert_transform_scale) + vert_transform_translation, 1.0);
    v_coords = (tex_matrix * position).xy;
    v_shade = vert_deform.z;
    gl_Position = vec4(matrix * vec3(position.xy + vert_deform.xy, 1.0), 1.0);
}
