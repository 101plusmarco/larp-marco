//! Guards `frameheap_view_entry_fill_q` against unbounded linear-probe infinite
//! loops when an entity object key is missing or stale-generation in the
//! title's SwissTable handle map.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use larp_game::handle_map::{self, GROUP, GROUP_BYTES, NULL_KEY, SLOT_BYTES, ViewEntryFill};

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TABLE: OnceLock<(ViewEntryFill, usize)> = OnceLock::new();
static MISSES: AtomicU64 = AtomicU64::new(0);

type Fill = extern "system" fn(u64, usize, usize, u64, u64, u64, u64) -> u64;

unsafe fn load<T: Copy>(address: usize) -> T {
    unsafe { (address as *const T).read_unaligned() }
}

unsafe fn global<T: Copy>(address: usize) -> T {
    unsafe { (address as *const T).read_volatile() }
}

unsafe fn key(t: &ViewEntryFill, image: usize, object: usize) -> Option<u32> {
    if object == 0 {
        return Some(NULL_KEY);
    }
    unsafe {
        let pool_type: u8 = load(object + t.pool_type_at);
        let pool: usize = global(image + t.pools + 8 * usize::from(pool_type));
        let base: u64 = load(pool + t.pool_base_at);
        let stride = u64::from(load::<u32>(pool + t.pool_stride_at));
        if stride == 0 {
            return None;
        }
        let index = ((object as u64).wrapping_sub(base) / stride) & 0x1_FFFF;
        let generations: usize = load(pool + t.pool_generations_at);
        let generation: u32 = load(generations + 4 * index as usize);
        Some(handle_map::key(pool_type, index, generation))
    }
}

unsafe fn is_missing(t: &ViewEntryFill, image: usize, key: u32) -> bool {
    unsafe {
        let groups: u32 = global(image + t.map_groups);
        let table: usize = global(image + t.map_table);
        if groups != 0 && table == 0 {
            return false;
        }
        let control = |g: usize| -> [u8; GROUP] { load(table + g * GROUP_BYTES) };
        let slot_key =
            |g: usize, s: usize| -> u32 { load(table + g * GROUP_BYTES + GROUP + s * SLOT_BYTES) };
        handle_map::probe_key(key, groups, control, slot_key).is_none()
    }
}

extern "system" fn entry_filling(
    id: u64,
    object: usize,
    item: usize,
    a: u64,
    b: u64,
    flag: u64,
    views: u64,
) -> u64 {
    let original: Fill = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    if let Some((t, image)) = TABLE.get()
        && let Some(k) = unsafe { key(t, *image, object) }
        && unsafe { is_missing(t, *image, k) }
    {
        let n = MISSES.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 16 || n.is_multiple_of(1024) {
            tracing::warn!(
                object = format_args!("{object:#x}"),
                key = format_args!("{k:#x}"),
                misses = n,
                "view_entry: missing object skipped to prevent unbounded handle-map spin"
            );
        }
        return 0;
    }
    original(id, object, item, a, b, flag, views)
}

pub fn install(blake3_hex: &str, base: usize) {
    let Some(t) = handle_map::sites(blake3_hex) else {
        return;
    };
    let _ = TABLE.set((t, base));
    match unsafe {
        larp_loader::detour(
            base + t.rva,
            t.entry,
            t.rip_relative,
            entry_filling as *const () as usize,
            &ORIGINAL,
        )
    } {
        Ok(()) => tracing::debug!(
            "hook: frameheap_view_entry_fill_q at title+{:#x} (handle-map spin guard)",
            t.rva
        ),
        Err(e) => tracing::warn!(
            "hook: frameheap_view_entry_fill_q at title+{:#x} not placed: {e}",
            t.rva
        ),
    }
}
