struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};
VSOut vs_main(uint id : SV_VertexID) {
    VSOut o;
    o.uv = float2((id << 1) & 2, id & 2);
    o.pos = float4(o.uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}
Texture2D src_tex : register(t0);
SamplerState lin_samp : register(s0);

float peak(float3 c) { return max(c.r, max(c.g, c.b)); }
float chroma(float3 c) { return peak(c) + peak(-c); }

float4 ps_main(VSOut i) : SV_Target {
    uint sw_u = 1;
    uint sh_u = 1;
    src_tex.GetDimensions(sw_u, sh_u);
    float2 src_size = float2((float)sw_u, (float)sh_u);
    float2 inv_src = 1.0 / src_size;
    float2 duv = float2(abs(ddx(i.uv.x)), abs(ddy(i.uv.y)));
    float2 ratio = src_size * duv;

    // For >= 2x downscales (1080p Balanced / 720p Eco on 4K), integrate the full
    // 4x4 texel footprint with supersampled bilinear taps to prevent aliasing.
    if (max(ratio.x, ratio.y) >= 1.95) {
        float2 d = 0.25 * duv;
        float3 box_avg = (
            src_tex.SampleLevel(lin_samp, i.uv + float2(-d.x, -d.y), 0).rgb +
            src_tex.SampleLevel(lin_samp, i.uv + float2( d.x, -d.y), 0).rgb +
            src_tex.SampleLevel(lin_samp, i.uv + float2(-d.x,  d.y), 0).rgb +
            src_tex.SampleLevel(lin_samp, i.uv + float2( d.x,  d.y), 0).rgb
        ) * 0.25;
        return float4(box_avg, 1.0);
    }

    // For precision Native/2.5K downscales (e.g. 3840x2160 -> 2800x1575 on high-DPI tablets):
    // 9-tap hardware-bilinear exact 4x4 Catmull-Rom bicubic + Contrast-Adaptive Sharpening,
    // strictly clamped to the local 2x2 source texel min/max to eliminate halo ringing.
    float2 sample_pos = i.uv * src_size;
    float2 tc1 = floor(sample_pos - 0.5) + 0.5;
    float2 f = sample_pos - tc1;
    float2 f2 = f * f;
    float2 f3 = f2 * f;

    float2 w0 = -0.5 * f3 + f2 - 0.5 * f;
    float2 w1 =  1.5 * f3 - 2.5 * f2 + 1.0;
    float2 w2 = -1.5 * f3 + 2.0 * f2 + 0.5 * f;
    float2 w3 =  0.5 * f3 - 0.5 * f2;

    float2 w12 = w1 + w2;
    float2 uv0  = (tc1 - 1.0) * inv_src;
    float2 uv12 = (tc1 + w2 / w12) * inv_src;
    float2 uv3  = (tc1 + 2.0) * inv_src;

    float3 row0 = src_tex.SampleLevel(lin_samp, float2(uv0.x,  uv0.y),  0).rgb * w0.x
                + src_tex.SampleLevel(lin_samp, float2(uv12.x, uv0.y),  0).rgb * w12.x
                + src_tex.SampleLevel(lin_samp, float2(uv3.x,  uv0.y),  0).rgb * w3.x;
    float3 row1 = src_tex.SampleLevel(lin_samp, float2(uv0.x,  uv12.y), 0).rgb * w0.x
                + src_tex.SampleLevel(lin_samp, float2(uv12.x, uv12.y), 0).rgb * w12.x
                + src_tex.SampleLevel(lin_samp, float2(uv3.x,  uv12.y), 0).rgb * w3.x;
    float3 row2 = src_tex.SampleLevel(lin_samp, float2(uv0.x,  uv3.y),  0).rgb * w0.x
                + src_tex.SampleLevel(lin_samp, float2(uv12.x, uv3.y),  0).rgb * w12.x
                + src_tex.SampleLevel(lin_samp, float2(uv3.x,  uv3.y),  0).rgb * w3.x;
    float3 bicubic = row0 * w0.y + row1 * w12.y + row2 * w3.y;

    float2 cas_step = inv_src * 1.35;
    float3 n = src_tex.SampleLevel(lin_samp, i.uv + float2(0.0, -cas_step.y), 0).rgb;
    float3 s = src_tex.SampleLevel(lin_samp, i.uv + float2(0.0,  cas_step.y), 0).rgb;
    float3 w = src_tex.SampleLevel(lin_samp, i.uv + float2(-cas_step.x, 0.0), 0).rgb;
    float3 e = src_tex.SampleLevel(lin_samp, i.uv + float2( cas_step.x, 0.0), 0).rgb;
    float3 neigh = (n + s + w + e) * 0.25;

    int2 max_coord = int2((int)sw_u - 1, (int)sh_u - 1);
    int2 c00 = clamp(int2(tc1), int2(0, 0), max_coord);
    int2 c11 = clamp(c00 + int2(1, 1), int2(0, 0), max_coord);
    float3 p00 = src_tex.Load(int3(c00.x, c00.y, 0)).rgb;
    float3 p10 = src_tex.Load(int3(c11.x, c00.y, 0)).rgb;
    float3 p01 = src_tex.Load(int3(c00.x, c11.y, 0)).rgb;
    float3 p11 = src_tex.Load(int3(c11.x, c11.y, 0)).rgb;

    float3 box_min = min(min(p00, p10), min(p01, p11));
    float3 box_max = max(max(p00, p10), max(p01, p11));

    // Luminance-only CAS sharpening so ClearType subpixel RGB fringes are never amplified,
    // plus subtle ClearType R/B dipole neutralization on achromatic UI backgrounds.
    const float3 luma_w = float3(0.299, 0.587, 0.114);
    float bic_luma = dot(bicubic, luma_w);
    float nei_luma = dot(neigh, luma_w);
    float3 sharpened = clamp(bicubic + 0.65 * (bic_luma - nei_luma), box_min, box_max);

    float nei_chroma = max(neigh.r, max(neigh.g, neigh.b)) - min(neigh.r, min(neigh.g, neigh.b));
    float neutral_bg = saturate((0.08 - nei_chroma) * 20.0);
    float rb_fringe = saturate(abs(sharpened.r - sharpened.b) * 5.0);
    float defringe = neutral_bg * rb_fringe * 0.58;
    float sharp_luma = dot(sharpened, luma_w);
    float3 defringed = clamp(
        lerp(sharpened, sharp_luma + (neigh - nei_luma), defringe),
        box_min,
        box_max
    );

    // Fit colour to luminance using 2x2 averages on both sides of a stroke.
    // Coloured glyphs keep their ink hue even when the background is neutral.
    float y = dot(defringed, luma_w);
    float low = dot(min(min(box_min, w), e), luma_w);
    float high = dot(max(max(box_max, w), e), luma_w);
    float edge = smoothstep(0.001, 0.034, min(y - low, high - y));
    float strength = smoothstep(0.055, 0.20, dot(box_max - box_min, luma_w));
    float neutral = min(min(chroma(p00), chroma(p10)), min(chroma(p01), chroma(p11)));
    neutral = min(neutral, min(min(chroma(w), chroma(e)), min(chroma(n), chroma(s))));
    float amount = edge * strength * (1.0 - smoothstep(0.08, 0.20, neutral));
    [branch] if (amount <= 0.0) return float4(defringed, 1.0);

    float2 center = tc1 + 0.5;
    float3 a = src_tex.SampleLevel(lin_samp, (center + float2(-1, -1)) * inv_src, 0).rgb;
    float3 b = src_tex.SampleLevel(lin_samp, (center + float2( 1, -1)) * inv_src, 0).rgb;
    float3 c = src_tex.SampleLevel(lin_samp, (center + float2(-1,  1)) * inv_src, 0).rgb;
    float3 d = src_tex.SampleLevel(lin_samp, (center + float2( 1,  1)) * inv_src, 0).rgb;
    float3 left  = src_tex.SampleLevel(lin_samp, (center + float2(-3, 0)) * inv_src, 0).rgb;
    float3 right = src_tex.SampleLevel(lin_samp, (center + float2( 3, 0)) * inv_src, 0).rgb;
    float3 mean = (a + b + c + d + left + right) / 6.0;
    float3 cov = (a * dot(a, luma_w) + b * dot(b, luma_w) +
                  c * dot(c, luma_w) + d * dot(d, luma_w) +
                  left * dot(left, luma_w) + right * dot(right, luma_w)) / 6.0
                  - mean * dot(mean, luma_w);
    float variance = dot(cov, luma_w);
    float3 slope = cov / max(0.00002, variance);
    // An ordinary colour boundary follows the local colour ramp. A horizontal
    // subpixel fringe departs from it. Leave solid icons and coloured lines alone.
    float3 top = p10 - p00, bottom = p11 - p01;
    float3 residual = max(abs(top - slope * dot(top, luma_w)),
                          abs(bottom - slope * dot(bottom, luma_w)));
    amount *= smoothstep(0.012, 0.052, peak(residual)) * smoothstep(0.00004, 0.0012, variance);

    // Reconstruct only chroma. Keep the sharpened luminance and reduce
    // saturation as needed to fit the RGB gamut without channel clipping.
    float3 fitted = mean + slope * (y - dot(mean, luma_w));
    float3 tint = (fitted - y) * smoothstep(0.025, 0.075, chroma(mean));
    float limit = min((1.0 - y) / max(0.0001, peak(tint)), y / max(0.0001, peak(-tint)));
    fitted = y + tint * min(1.0, limit);
    amount *= smoothstep(0.018, 0.05, peak(abs(defringed - fitted)));
    return float4(lerp(defringed, fitted, amount), 1.0);
}
