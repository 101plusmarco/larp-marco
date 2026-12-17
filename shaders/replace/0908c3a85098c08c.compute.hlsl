// 0908c3a85098c08c, compute: CS_CloudDensityField, the clouds' density volume. One thread per cell p = 4 g + t
// (numthreads 4, 4, 4) of table 1 +0x0's 3D target, which gets four channels.
//
// Computes each channel by sampling only the textures and LUT entries that channel actually reads,
// and skips blurring channels held at 0 by the mid-height test. Arithmetic matches the translator's
// order and precision (`precise` before UV coordinates, legacy zero-multiply rule, ordered blur sums
// via non-reorderable `mad(..., one, sum)`). Descriptor slots are hoisted once per thread.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

SamplerState map_sampler : register(s0, space0);
SamplerState lut_sampler : register(s1, space0);

ByteAddressBuffer table_lists : register(t252, space1);

static const uint MAX_BYTE = 2147483584u;

static const int2 OFFSETS[4] = { int2(1, 1), int2(-1, 1), int2(-1, -1), int2(1, -1) };

// The list entry for byte b of the table whose user-data dword is t.
uint table_entry(uint t, uint b) { return table_lists.Load(((t + b) >> 5u) << 2u); }

// A Texture2D<float4> of table 0 at byte b.
Texture2D<float4> texture_at(uint b) { return ResourceDescriptorHeap[min(table_entry(ud[1].x, b), NULL_SLOT)]; }

// a * b by v_mul_legacy_f32: +0 when an operand is 0.
float legacy(float a, float b)
{
    precise float product = a * b;
    precise bool zero = a == 0.0f || b == 0.0f;
    return zero ? 0.0f : product;
}

// x clamped to [0, 1] as the translation makes v_max_f32 x, x with clamp.
float clamped(float x) { return saturate(max(x, x)); }

// Channel k at (u, v); h the height.
float channel(uint k, float2 uv, float h, Texture2D<float4> map_a, Texture2D<float4> map_b, Texture2D<float4> lut)
{
    if (k == 3u)
    {
        float b = clamped(map_b.SampleLevel(map_sampler, uv, 0.0f).x);
        return 0.0f < b ? lut.SampleLevel(lut_sampler, float2(b, h), 0.0f).w : 0.0f;
    }
    float4 a = map_a.SampleLevel(map_sampler, uv, 0.0f);
    if (k == 0u)
    {
        float ax = clamped(a.x), ay = clamped(a.y);
        if (!(0.0f < ax || 0.0f < ay))
            return 0.0f;
        return max(lut.SampleLevel(lut_sampler, float2(ax, h), 0.0f).x, lut.SampleLevel(lut_sampler, float2(ay, h), 0.0f).y);
    }
    float c = clamped(k == 1u ? a.z : a.w);
    if (!(0.0f < c))
        return 0.0f;
    float4 l = lut.SampleLevel(lut_sampler, float2(c, h), 0.0f);
    return k == 1u ? l.z : l.w;
}

[numthreads(4, 4, 4)]
void main(uint3 group : SV_GroupID, uint3 t : SV_GroupThreadID)
{
    uint3 p = (group << 2u) + t;

    uint ce = table_entry(ud[1].x, 0xca0u);
    ByteAddressBuffer constants = ResourceDescriptorHeap[min((ce >> 31u) != 0u ? HEAP_VIEW_SLOT : ce, NULL_SLOT)];
    uint cb = (ce >> 31u) != 0u ? ce << 4u : 0u;
    uint3 d = constants.Load4(min(cb + 0x8e0u, MAX_BYTE)).yzw;
    float2 shear = asfloat(constants.Load4(min(cb + 0xb10u, MAX_BYTE)).zw);
    float radius[4] = {
        asfloat(constants.Load4(min(cb + 0xbc0u, MAX_BYTE)).y),
        asfloat(constants.Load4(min(cb + 0xc30u, MAX_BYTE)).y),
        asfloat(constants.Load4(min(cb + 0xca0u, MAX_BYTE)).y),
        asfloat(constants.Load4(min(cb + 0xd10u, MAX_BYTE)).y) };

    // Hoist immutable descriptor heap lookups once per thread.
    Texture2D<float4> map_a = texture_at(0x880u);
    Texture2D<float4> map_b = texture_at(0x760u);
    Texture2D<float4> lut = texture_at(0x7c0u);

    precise float pz = 0.5f + float(p.z);
    precise float px = 0.5f + float(p.x);
    precise float py = 0.5f + float(p.y);
    precise float iz = 1.0f / float(d.z);
    precise float ix = 1.0f / float(d.x);
    precise float iy = 1.0f / float(d.y);
    float h = legacy(pz, iz);
    float bu = legacy(px, ix);
    float bv = legacy(py, iy);
    float2 at = float2(mad(shear.x, h, bu), mad(shear.y, h, bv));
    precise bool low = 0.5f > h;

    float value[4];
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
        value[k] = (k == 2u && !low) || (k == 3u && low) ? 0.0f : channel(k, at, h, map_a, map_b, lut);

    [unroll]
    for (uint c = 0u; c < 4u; ++c)
    {
        precise bool flat = 0.0f >= radius[c];
        if (flat || (c == 2u && !low) || (c == 3u && low))
            continue;
        float sum = value[c];
        float one = float(min(WaveGetLaneCount(), 1u));   // 1.0, opaque to reassociation
        [unroll]
        for (uint i = 0u; i < 4u; ++i)
        {
            float ou = legacy(float(OFFSETS[i].x), radius[c]);
            float ov = legacy(float(OFFSETS[i].y), radius[c]);
            float2 place = float2(mad(ou, ix, at.x), mad(ov, iy, at.y));
            sum = mad(channel(c, place, h, map_a, map_b, lut), one, sum);
        }
        float scaled = asfloat(0x3e4ccccdu) * sum;
        value[c] = (asuint(sum) << 1u) == 0u ? 0.0f : scaled;
    }

    RWTexture3D<float4> target = ResourceDescriptorHeap[min(table_entry(ud[1].y, 0x0u), NULL_SLOT)];
    target[p] = float4(value[0], value[1], value[2], value[3]);
}
