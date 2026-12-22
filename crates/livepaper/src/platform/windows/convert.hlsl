// Fallback conversion/scaling when the GPU offers no video processor (and on WARP).

cbuffer Crop : register(b0)
{
    float4 crop;     // (u0, v0, du, dv)
    float4 uv_clamp; // (min_u, min_v, max_u, max_v)
};

struct V
{
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};

// One triangle covering the viewport; the viewport is the destination rectangle.
V vs_main(uint id : SV_VertexID)
{
    V o;
    float2 t = float2((id << 1) & 2, id & 2);
    o.pos = float4(t * float2(2, -2) + float2(-1, 1), 0, 1);
    o.uv = crop.xy + t * crop.zw;
    return o;
}

SamplerState lin : register(s0);
Texture2DArray<float> luma : register(t0);
Texture2DArray<float2> chroma : register(t1);

// NV12, BT.709 limited range -> RGB.
float4 ps_nv12(V i) : SV_Target
{
    float2 uv = clamp(i.uv, uv_clamp.xy, uv_clamp.zw);
    float y = (luma.Sample(lin, float3(uv, 0)) - 16.0 / 255.0) * 1.164383;
    float2 c = chroma.Sample(lin, float3(uv, 0)) - 0.5;
    float3 rgb = float3(y + 1.792741 * c.y,
                        y - 0.213249 * c.x - 0.532909 * c.y,
                        y + 2.112402 * c.x);
    return float4(saturate(rgb), 1);
}
