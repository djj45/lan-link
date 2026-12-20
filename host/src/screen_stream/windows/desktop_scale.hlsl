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

// Nine bilinear taps implement a four-by-four Catmull-Rom filter.
float3 catmull_rom(float2 sample_pos, float2 tc1, float2 inv_src) {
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
    return row0 * w0.y + row1 * w12.y + row2 * w3.y;
}

float4 ps_main(VSOut i) : SV_Target {
    uint sw_u = 1;
    uint sh_u = 1;
    src_tex.GetDimensions(sw_u, sh_u);
    float2 src_size = float2((float)sw_u, (float)sh_u);
    float2 inv_src = 1.0 / src_size;
    float2 duv = float2(abs(ddx(i.uv.x)), abs(ddy(i.uv.y)));
    float2 ratio = src_size * duv;

    // Near two source pixels per output pixel a single sample can miss a
    // thin stroke. Blend in area coverage while keeping the text correction.
    // Coarser outputs fade back to area filtering for alias control.
    float scale = max(ratio.x, ratio.y);
    float coverage = smoothstep(1.56, 1.9, scale);
    float coarse = smoothstep(2.02, 2.6, scale);
    float3 box_avg = 0;
    [branch] if (coverage > 0.0) {
        // An exact one-source-pixel separation cancels alternating rows
        // even at a fractional phase, e.g. a 3840 -> 1929 resize.
        float2 blend = smoothstep(1.56, 1.9, ratio) * (1.0 - coarse);
        float2 d = lerp(0.25 * duv, 0.5 * inv_src, blend);
        box_avg = (
            src_tex.SampleLevel(lin_samp, i.uv + float2(-d.x, -d.y), 0).rgb +
            src_tex.SampleLevel(lin_samp, i.uv + float2( d.x, -d.y), 0).rgb +
            src_tex.SampleLevel(lin_samp, i.uv + float2(-d.x,  d.y), 0).rgb +
            src_tex.SampleLevel(lin_samp, i.uv + float2( d.x,  d.y), 0).rgb
        ) * 0.25;
        if (coarse >= 1.0) return float4(box_avg, 1.0);
    }

    float2 sample_pos = i.uv * src_size;
    float2 tc1 = floor(sample_pos - 0.5) + 0.5;
    float3 filtered = box_avg;
    [branch] if (coverage < 1.0) {
        filtered = lerp(catmull_rom(sample_pos, tc1, inv_src), box_avg, coverage);
    }

    float2 cas_step = inv_src * 1.35;
    float3 n = src_tex.SampleLevel(lin_samp, i.uv + float2(0.0, -cas_step.y), 0).rgb;
    float3 s = src_tex.SampleLevel(lin_samp, i.uv + float2(0.0,  cas_step.y), 0).rgb;
    float3 w = src_tex.SampleLevel(lin_samp, i.uv + float2(-cas_step.x, 0.0), 0).rgb;
    float3 e = src_tex.SampleLevel(lin_samp, i.uv + float2( cas_step.x, 0.0), 0).rgb;
    // Use adjacent area averages for the sharpening reference at ~2x.
    // Point samples would bring the same high-frequency aliasing back.
    float2 center = tc1 + 0.5;
    float3 a = src_tex.SampleLevel(lin_samp, (center + float2(-1, -1)) * inv_src, 0).rgb;
    float3 b = src_tex.SampleLevel(lin_samp, (center + float2( 1, -1)) * inv_src, 0).rgb;
    float3 c = src_tex.SampleLevel(lin_samp, (center + float2(-1,  1)) * inv_src, 0).rgb;
    float3 d = src_tex.SampleLevel(lin_samp, (center + float2( 1,  1)) * inv_src, 0).rgb;
    float3 neigh = lerp(n + s + w + e, a + b + c + d, coverage) * 0.25;

    int2 max_coord = int2((int)sw_u - 1, (int)sh_u - 1);
    int2 c00 = clamp(int2(tc1), int2(0, 0), max_coord);
    int2 c11 = clamp(c00 + int2(1, 1), int2(0, 0), max_coord);
    float3 p00 = src_tex.Load(int3(c00.x, c00.y, 0)).rgb;
    float3 p10 = src_tex.Load(int3(c11.x, c00.y, 0)).rgb;
    float3 p01 = src_tex.Load(int3(c00.x, c11.y, 0)).rgb;
    float3 p11 = src_tex.Load(int3(c11.x, c11.y, 0)).rgb;

    float3 box_min = min(min(p00, p10), min(p01, p11));
    float3 box_max = max(max(p00, p10), max(p01, p11));

    box_min = min(box_min, lerp(box_min, box_avg, coverage));
    box_max = max(box_max, lerp(box_max, box_avg, coverage));

    // Luminance-only CAS sharpening so ClearType subpixel RGB fringes are never amplified,
    // plus subtle ClearType R/B dipole neutralization on achromatic UI backgrounds.
    const float3 luma_w = float3(0.299, 0.587, 0.114);
    float pixel_luma = dot(filtered, luma_w);
    float nei_luma = dot(neigh, luma_w);
    float3 sharpened = clamp(filtered + 0.65 * (pixel_luma - nei_luma), box_min, box_max);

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
    [branch] if (amount <= 0.0) return float4(lerp(defringed, box_avg, coarse), 1.0);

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
    return float4(lerp(lerp(defringed, fitted, amount), box_avg, coarse), 1.0);
}
