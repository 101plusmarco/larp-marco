// a25ed0e3d4d521ba, compute: CS_ProjectionIteration, one Jacobi step of a pressure volume.
// One group of 4x4x4 threads (numthreads 4, 4, 4) per block of 4x4x4 cells; cell p = 4 g + t + 1.
//
// Populates the 6x6x6 LDS tile (block + 6 halo faces), synchronizes with a wave-size-independent
// GroupMemoryBarrierWithGroupSync(), and performs the exact 6-neighbor Jacobi update with NaN
// fallback and legacy zero-multiply semantics.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_SHIFT_SLOT = 2097151u;

groupshared float tile[216];

// The list entry for byte b of table 1 (user-data dword 5).
uint table_entry(uint b) { return table_lists.Load(((ud[1].y + b) >> 5u) << 2u); }

// The LDS cell of the tile at (a, b, c).
uint cell(uint3 c) { return c.x * 36u + c.y * 6u + c.z; }

// n, or the cell's own value when n is NaN.
float taken(float n, float own) { return isnan(n) ? own : n; }

[numthreads(4, 4, 4)]
void main(uint3 group : SV_GroupID, uint3 t : SV_GroupThreadID)
{
    RWTexture3D<float4> source = ResourceDescriptorHeap[min(table_entry(0x40u), NULL_SLOT)];
    uint3 base = (group << 2u) + 1u;
    uint3 p = base + t;

    // Load the 4x4x4 block and its 6 halo faces into LDS.
    float2 own = source[p].xy;
    tile[cell(t + 1u)] = own.x;
    int hx = t.y < 2u ? int(t.x) : (t.y < 3u ? -1 : 4);
    int hy = t.y < 2u ? (t.y == 0u ? -1 : 4) : int(t.x);
    uint3 face = uint3(uint(hx + 1), uint(hy + 1), t.z + 1u);
    tile[cell(face)] = source[base + face - 1u].x;
    if (t.z < 2u)
    {
        uint hz = t.z == 0u ? 0u : 5u;
        tile[cell(uint3(t.x + 1u, t.y + 1u, hz))] = source[base + uint3(t.x, t.y, hz) - uint3(0u, 0u, 1u)].x;
    }
    GroupMemoryBarrierWithGroupSync();

    float c = own.x;
    if (isnan(c))
        return;

    uint e = table_entry(0x0u);
    ByteAddressBuffer params = ResourceDescriptorHeap[min((e >> 31u) != 0u ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    uint shift = (e >> 31u) != 0u ? e << 4u : view_shifts.Load(min(e, MAX_SHIFT_SLOT) << 2u);
    float k = asfloat(params.Load(min(max(0xa8u, 0xa8u + shift), MAX_BYTE)));

    RWTexture3D<float4> target = ResourceDescriptorHeap[min(table_entry(0x20u), NULL_SLOT)];
    float kept = target[p].y;

    uint at = cell(t + 1u);
    float xm = taken(tile[at - 36u], c);
    float xp = taken(tile[at + 36u], c);
    float yp = taken(tile[at + 6u], c);
    float ym = taken(tile[at - 6u], c);
    float zp = taken(tile[at + 1u], c);
    float zm = taken(tile[at - 1u], c);

    precise float sum = xp + xm;
    sum = sum + yp;
    sum = sum + ym;
    sum = sum + zp;
    precise float kk = k * k;
    sum = sum + zm;
    precise float nkk = -kk;
    // Past the multiply-add, nothing is `precise`: the compiler would carry it back to the FMad.
    float fused = mad(nkk, own.y, sum);
    float scaled = asfloat(0x3e2aaaabu) * fused;
    float r = (asuint(fused) << 1u) == 0u ? 0.0f : scaled;
    target[p] = float4(r, kept, r, r);
}
