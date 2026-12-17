//! SwissTable-style handle map probing for guarding `frameheap_view_entry_fill_q`
//! against unbounded linear-probe infinite spins on missing/stale-generation keys.

pub const GROUP: usize = 16;
pub const GROUP_BYTES: usize = GROUP + GROUP * SLOT_BYTES;
pub const SLOT_BYTES: usize = 8;
pub const FREE_SLOT: u8 = 0x80;
pub const NULL_KEY: u32 = 0x1_FFFF;
pub const SLOT_BITS: u32 = 0x3F_FFFF;

pub fn hash(key: u32) -> u32 {
    let mut h = key ^ (key >> 16);
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    h = h.wrapping_mul(0xC2B2_AE35);
    h ^ (h >> 16)
}

pub fn key(pool_type: u8, index: u64, generation: u32) -> u32 {
    ((u32::from(pool_type) & 0x1F) << 17)
        | (index as u32 & 0x1_FFFF)
        | ((generation << 5) & 0xFFC0_0000)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotPosition {
    pub group: usize,
    pub slot: usize,
}

pub fn probe_key(
    key: u32,
    groups: u32,
    control: impl Fn(usize) -> [u8; GROUP],
    slot_key: impl Fn(usize, usize) -> u32,
) -> Option<SlotPosition> {
    if groups == 0 {
        return None;
    }
    let h = hash(key);
    let tag = (h & 0x7F) as u8;
    let mask = groups.wrapping_sub(1);
    let mut g = h >> 7;
    for _ in 0..groups {
        let group = (g & mask) as usize;
        let bytes = control(group);
        for (slot, &byte) in bytes.iter().enumerate() {
            if byte == tag && slot_key(group, slot) == key {
                return Some(SlotPosition { group, slot });
            }
        }
        g = g.wrapping_add(1);
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MissReport {
    pub full: usize,
    pub same_slot: Option<u32>,
}

pub fn describe_miss(
    key: u32,
    groups: u32,
    control: impl Fn(usize) -> [u8; GROUP],
    slot_key: impl Fn(usize, usize) -> u32,
) -> MissReport {
    let mut c = MissReport::default();
    for group in 0..groups as usize {
        for (slot, &byte) in control(group).iter().enumerate() {
            if byte & FREE_SLOT != 0 {
                continue;
            }
            c.full += 1;
            let k = slot_key(group, slot);
            if c.same_slot.is_none() && k != key && k & SLOT_BITS == key & SLOT_BITS {
                c.same_slot = Some(k);
            }
        }
    }
    c
}

#[derive(Debug, Clone, Copy)]
pub struct ViewEntryFill {
    pub rva: usize,
    pub entry: &'static [u8],
    pub rip_relative: &'static [usize],
    pub pools: usize,
    pub pool_type_at: usize,
    pub pool_base_at: usize,
    pub pool_stride_at: usize,
    pub pool_generations_at: usize,
    pub map_groups: usize,
    pub map_count: usize,
    pub map_table: usize,
    pub readers: usize,
}

const KNOWN_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const SITES: ViewEntryFill = ViewEntryFill {
    rva: 0x50E_B750,
    entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
    rip_relative: &[],
    pools: 0xABB_E7C0,
    pool_type_at: 0x30,
    pool_base_at: 0,
    pool_stride_at: 8,
    pool_generations_at: 0x28,
    map_groups: 0x876_FC48,
    map_count: 0x876_FC4C,
    map_table: 0x876_FC50,
    readers: 0x8D7_A9B0,
};

pub fn sites(blake3_hex: &str) -> Option<ViewEntryFill> {
    KNOWN_BUILD
        .eq_ignore_ascii_case(blake3_hex)
        .then_some(SITES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_finds_present_key_and_terminates_on_full_table_miss() {
        let k = key(3, 42, 7);
        let h = hash(k);
        let tag = (h & 0x7F) as u8;
        let g = ((h >> 7) & 3) as usize;
        let found = probe_key(
            k,
            4,
            |group| {
                let mut c = [FREE_SLOT; GROUP];
                if group == g {
                    c[5] = tag;
                }
                c
            },
            |group, slot| if group == g && slot == 5 { k } else { 0 },
        );
        assert_eq!(found, Some(SlotPosition { group: g, slot: 5 }));

        // Completely full table with wrong keys must return None without spinning.
        let miss = probe_key(k, 4, |_| [tag; GROUP], |_, _| k ^ 1);
        assert_eq!(miss, None);
    }
}
