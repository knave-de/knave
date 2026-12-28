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

// Transfer function IDs matching ColorTransfer::shader_id.
// 0 = sRGB, 1 = gamma 2.2, 2 = gamma 2.8, 3 = BT.1886 (2.4),
// 4 = linear/scRGB, 5 = ST 2084 PQ, 6 = HLG, 7 = custom power.
uniform int src_tf;
uniform int dst_tf;
uniform float src_power;
uniform float dst_power;
uniform mat3 color_matrix;
uniform float src_ref_nits;
uniform float src_max_nits;
uniform float dst_ref_nits;
uniform float dst_max_nits;

vec3 decode_eotf(vec3 c, int tf, float p) {
    vec3 s = sign(c);
    vec3 a = abs(c);
    if (tf == 0) {
        vec3 low = a / 12.92;
        vec3 high = pow((a + 0.055) / 1.055, vec3(2.4));
        return s * mix(low, high, step(vec3(0.04045), a));
    } else if (tf == 1) {
        return s * pow(a, vec3(2.2));
    } else if (tf == 2) {
        return s * pow(a, vec3(2.8));
    } else if (tf == 3) {
        return s * pow(a, vec3(2.4));
    } else if (tf == 5) {
        // ST 2084 PQ EOTF -> linear normalized to 10000 nits.
        const float m1 = 0.1593017578125;
        const float m2 = 78.84375;
        const float c1 = 0.8359375;
        const float c2 = 18.8515625;
        const float c3 = 18.6875;
        vec3 ep = pow(max(a, vec3(0.0)), vec3(1.0 / m2));
        vec3 num = max(ep - c1, vec3(0.0));
        vec3 den = max(c2 - c3 * ep, vec3(1e-6));
        return s * pow(num / den, vec3(1.0 / m1)) * 10000.0;
    } else if (tf == 6) {
        // HLG inverse OETF scaled to src_max_nits.
        const float a_h = 0.17883277;
        const float b_h = 0.28466892;
        const float c_h = 0.55991073;
        vec3 lo = (a * a) / 3.0;
        vec3 hi = (exp((a - c_h) / a_h) + b_h) / 12.0;
        return s * mix(lo, hi, step(vec3(0.5), a)) * src_max_nits;
    } else if (tf == 7) {
        return s * pow(a, vec3(max(p, 0.1)));
    }
    return c;
}

vec3 encode_oetf(vec3 c, int tf, float p) {
    vec3 v = max(c, vec3(0.0));
    if (tf == 0) {
        vec3 low = v * 12.92;
        vec3 high = 1.055 * pow(v, vec3(1.0 / 2.4)) - 0.055;
        return clamp(mix(low, high, step(vec3(0.0031308), v)), 0.0, 1.0);
    } else if (tf == 1) {
        return clamp(pow(v, vec3(1.0 / 2.2)), 0.0, 1.0);
    } else if (tf == 2) {
        return clamp(pow(v, vec3(1.0 / 2.8)), 0.0, 1.0);
    } else if (tf == 3) {
        return clamp(pow(v, vec3(1.0 / 2.4)), 0.0, 1.0);
    } else if (tf == 5) {
        // Linear nits -> ST 2084 PQ.
        const float m1 = 0.1593017578125;
        const float m2 = 78.84375;
        const float c1 = 0.8359375;
        const float c2 = 18.8515625;
        const float c3 = 18.6875;
        vec3 y = clamp(v / 10000.0, 0.0, 1.0);
        vec3 yp = pow(y, vec3(m1));
        return pow((c1 + c2 * yp) / (1.0 + c3 * yp), vec3(m2));
    } else if (tf == 6) {
        // Linear nits normalized by dst_max_nits -> HLG OETF.
        const float a_h = 0.17883277;
        const float b_h = 0.28466892;
        const float c_h = 0.55991073;
        vec3 e = clamp(v / max(dst_max_nits, 1.0), 0.0, 1.0);
        vec3 lo = sqrt(3.0 * e);
        vec3 hi = a_h * log(max(12.0 * e - b_h, vec3(1e-6))) + c_h;
        return mix(lo, hi, step(vec3(1.0 / 12.0), e));
    } else if (tf == 7) {
        return clamp(pow(v, vec3(1.0 / max(p, 0.1))), 0.0, 1.0);
    }
    return v;
}

vec3 tone_map(vec3 nits, float peak_src, float peak_dst) {
    if (peak_src <= peak_dst * 1.02) {
        return max(nits, vec3(0.0));
    }
    // Extended Reinhard luminance rolloff preserving hue and chromaticity.
    float luma = max(dot(nits, vec3(0.2126, 0.7152, 0.0722)), 1e-5);
    float s = luma / max(peak_dst, 1.0);
    float p = peak_src / max(peak_dst, 1.0);
    float mapped = s * (1.0 + s / (p * p)) / (1.0 + s);
    return max(nits * (mapped * peak_dst / luma), vec3(0.0));
}

void main() {
    vec4 color = texture2D(tex, v_coords);
#ifdef NO_ALPHA
    color.a = 1.0;
#endif
    // Unpremultiply before nonlinear transfer and matrix operations.
    vec3 rgb = (color.a > 1e-5) ? (color.rgb / color.a) : vec3(0.0);

    vec3 linear = decode_eotf(rgb, src_tf, src_power);
    // Express linear light in absolute cd/m^2 anchored at reference white.
    vec3 nits = (src_tf == 5 || src_tf == 6) ? linear : (linear * src_ref_nits);

    nits = color_matrix * nits;
    nits = tone_map(nits, src_max_nits, dst_max_nits);

    // Output encoding expects nits for PQ/HLG or reference-white-relative for SDR/linear.
    vec3 dst_input = (dst_tf == 5 || dst_tf == 6) ? nits : (nits / max(dst_ref_nits, 1.0));
    vec3 encoded = encode_oetf(dst_input, dst_tf, dst_power);
    gl_FragColor = vec4(encoded * color.a, color.a) * alpha;
}
