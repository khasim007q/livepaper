// Fallback conversion/scaling when the GPU offers no video processor (and on WARP).

cbuffer Crop : register(b0)
{
    float2 uv_offset;
    float2 uv_scale;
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
    o.uv = uv_offset + t * uv_scale;
    return o;
}

SamplerState lin : register(s0);
Texture2D<float> luma : register(t0);
Texture2D<float2> chroma : register(t1);
Texture2D<float4> rgba : register(t0);

// NV12, BT.709 limited range -> RGB.
float4 ps_nv12(V i) : SV_Target
{
    float y = (luma.Sample(lin, i.uv) - 16.0 / 255.0) * 1.164383;
    float2 c = chroma.Sample(lin, i.uv) - 0.5;
    float3 rgb = float3(y + 1.792741 * c.y,
                        y - 0.213249 * c.x - 0.532909 * c.y,
                        y + 2.112402 * c.x);
    return float4(saturate(rgb), 1);
}

float4 ps_bgra(V i) : SV_Target
{
    return float4(rgba.Sample(lin, i.uv).rgb, 1);
}
