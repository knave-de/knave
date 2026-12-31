#version 100
//_DEFINES_
#ifdef EXTERNAL
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#ifdef EXTERNAL
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
varying vec2 v_coords;
uniform float alpha;
uniform vec2 extent;
uniform vec4 radii;
uniform vec4 mask_rect;
uniform vec2 direction;
uniform float blur_radius;
uniform float flip_y;
#ifdef DEBUG_FLAGS
uniform float tint;
#endif
float distance_box(vec2 p) {
    vec2 box_size = mask_rect.zw;
    float r = p.x < box_size.x*0.5 ? (p.y < box_size.y*0.5 ? radii.x : radii.w) : (p.y < box_size.y*0.5 ? radii.y : radii.z);
    vec2 q = abs(p-box_size*0.5)-box_size*0.5+r;
    return min(max(q.x,q.y),0.0)+length(max(q,0.0))-r;
}
void main() {
    vec4 color = vec4(0.0);
    if (blur_radius <= 0.0) {
        color = texture2D(tex,v_coords);
#ifdef NO_ALPHA
        color.a = 1.0;
#endif
    } else {
        // Precomputed normalized weights for exp(-4.5 * (i / 8.0)^2), i = -8..=8.
        vec2 step_uv = direction * (blur_radius / 8.0) / extent;
        vec2 min_uv = vec2(0.5) / extent;
        vec2 max_uv = vec2(1.0) - min_uv;
        color = texture2D(tex, clamp(v_coords, min_uv, max_uv)) * 0.14980486;
        color += (texture2D(tex, clamp(v_coords + step_uv * 1.0, min_uv, max_uv)) + texture2D(tex, clamp(v_coords - step_uv * 1.0, min_uv, max_uv))) * 0.13963348;
        color += (texture2D(tex, clamp(v_coords + step_uv * 2.0, min_uv, max_uv)) + texture2D(tex, clamp(v_coords - step_uv * 2.0, min_uv, max_uv))) * 0.11307864;
        color += (texture2D(tex, clamp(v_coords + step_uv * 3.0, min_uv, max_uv)) + texture2D(tex, clamp(v_coords - step_uv * 3.0, min_uv, max_uv))) * 0.07956076;
        color += (texture2D(tex, clamp(v_coords + step_uv * 4.0, min_uv, max_uv)) + texture2D(tex, clamp(v_coords - step_uv * 4.0, min_uv, max_uv))) * 0.04863452;
        color += (texture2D(tex, clamp(v_coords + step_uv * 5.0, min_uv, max_uv)) + texture2D(tex, clamp(v_coords - step_uv * 5.0, min_uv, max_uv))) * 0.02582960;
        color += (texture2D(tex, clamp(v_coords + step_uv * 6.0, min_uv, max_uv)) + texture2D(tex, clamp(v_coords - step_uv * 6.0, min_uv, max_uv))) * 0.01191840;
        color += (texture2D(tex, clamp(v_coords + step_uv * 7.0, min_uv, max_uv)) + texture2D(tex, clamp(v_coords - step_uv * 7.0, min_uv, max_uv))) * 0.00477799;
        color += (texture2D(tex, clamp(v_coords + step_uv * 8.0, min_uv, max_uv)) + texture2D(tex, clamp(v_coords - step_uv * 8.0, min_uv, max_uv))) * 0.00166418;
#ifdef NO_ALPHA
        color.a = 1.0;
#endif
    }
    vec2 local = vec2(v_coords.x, mix(v_coords.y,1.0-v_coords.y,flip_y))*extent - mask_rect.xy;
    float coverage = 1.0-smoothstep(-0.5,0.5,distance_box(local));
    gl_FragColor = color * alpha * coverage;
}
