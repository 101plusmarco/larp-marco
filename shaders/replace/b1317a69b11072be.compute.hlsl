// b1317a69b11072be, compute: CS_VirtualTable_SortJobs, one counting-sort pass over the top byte of a list of words.
// One group of 256 threads (numthreads 256, 1, 1); wave-size-independent.
//
// Counts top-byte buckets into LDS, computes an exclusive prefix sum across the 256 bins via
// 16-wide blocks with branchless block-total accumulation, and scatters sorted elements to output.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };

ByteAddressBuffer table_lists : register(t252, space1);

static const uint MAX_ELEMENT = 134217727u;

groupshared uint bins[256];
groupshared uint block_totals[16];

// The view slot in the list entry for byte b of table 1 (user-data dword 5).
uint table_slot(uint b) { return min(table_lists.Load(((ud[1].y + b) >> 5u) << 2u), NULL_SLOT); }

[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex)
{
    uint g = group.x + ud[2].z;
    if (g != 0u)
        return;

    bins[t] = 0u;
    GroupMemoryBarrierWithGroupSync();

    RWBuffer<float4> lengths = ResourceDescriptorHeap[table_slot(0x40u)];
    uint n = asuint(lengths[min(ud[1].z, MAX_ELEMENT)].x);
    Buffer<float4> words = ResourceDescriptorHeap[table_slot(0x0u)];

    for (uint j = t; j < n; j += 256u)
    {
        uint w = asuint(words[min(j, MAX_ELEMENT)].x);
        InterlockedAdd(bins[w >> 24u], 1u);
    }
    GroupMemoryBarrierWithGroupSync();

    // Exclusive prefix sum across 256 bins in 16 blocks of 16.
    if (t < 16u)
    {
        uint sum = 0u;
        uint base = t << 4u;
        [unroll]
        for (uint k = 0u; k < 16u; ++k)
        {
            uint count = bins[base + k];
            bins[base + k] = sum;
            sum += count;
        }
        block_totals[t] = sum;
    }
    GroupMemoryBarrierWithGroupSync();

    uint blk = t >> 4u;
    uint before = 0u;
    [unroll]
    for (uint b = 0u; b < 15u; ++b)
        before += (b < blk) ? block_totals[b] : 0u;
    bins[t] += before;
    GroupMemoryBarrierWithGroupSync();

    RWBuffer<float4> sorted = ResourceDescriptorHeap[table_slot(0x20u)];
    for (uint i = t; i < n; i += 256u)
    {
        float x = words[min(i, MAX_ELEMENT)].x;
        uint place;
        InterlockedAdd(bins[asuint(x) >> 24u], 1u, place);
        sorted[min(place, MAX_ELEMENT)] = float4(x, x, x, x);
    }
}
