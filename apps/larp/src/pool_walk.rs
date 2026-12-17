//! Bounds the title's pool free-list allocation walks against cycles,
//! out-of-bounds links, and `> 0x7FFF` sign-extension sentinel corruption
//! (`LARP_POOL_WALK_GUARD=0` disables).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use larp_game::free_list::{self, Direction, FreeListSites, NODE_BYTES, Node, SIZE_AT, Walk};

static FROM_HEAD: AtomicUsize = AtomicUsize::new(0);
static FROM_TAIL: AtomicUsize = AtomicUsize::new(0);
static SITES: OnceLock<(FreeListSites, usize)> = OnceLock::new();
static REFUSED: AtomicU64 = AtomicU64::new(0);

type Fit = extern "system" fn(usize, usize) -> usize;

unsafe fn load<T: Copy>(address: usize) -> T {
    unsafe { (address as *const T).read_unaligned() }
}

unsafe fn global<T: Copy>(address: usize) -> T {
    unsafe { (address as *const T).read_volatile() }
}

unsafe fn check_refused(
    s: &FreeListSites,
    image: usize,
    direction: Direction,
    size: u32,
) -> Option<Walk> {
    unsafe {
        let nodes: usize = global(image + s.nodes);
        if nodes == 0 {
            return None;
        }
        let count: u32 = global(image + s.count);
        let head: u16 = global(image + s.head);
        let sentinel: u16 = global(image + s.sentinel);
        let node = |i: u16| {
            let at = nodes + usize::from(i) * NODE_BYTES;
            Node {
                links: load(at),
                size: load(at + SIZE_AT),
            }
        };
        let walk = free_list::walk(head, sentinel, count, size, direction, node);
        match walk {
            Walk::Ends(_) => None,
            other => Some(other),
        }
    }
}

fn fit(direction: Direction, original: &AtomicUsize, node: usize, size: usize) -> usize {
    let original: Fit = unsafe { std::mem::transmute(original.load(Ordering::Acquire)) };
    if let Some((s, image)) = SITES.get()
        && let Some(stop) = unsafe { check_refused(s, *image, direction, size as u32) }
    {
        let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 16 || n.is_multiple_of(1024) {
            tracing::warn!(
                ?direction,
                size,
                ?stop,
                refusals = n,
                "pool_walk: broken free-list walk refused to prevent infinite spin"
            );
        }
        return 0;
    }
    original(node, size)
}

extern "system" fn fit_from_head(node: usize, size: usize) -> usize {
    fit(Direction::FromHead, &FROM_HEAD, node, size)
}

extern "system" fn fit_from_tail(node: usize, size: usize) -> usize {
    fit(Direction::FromTail, &FROM_TAIL, node, size)
}

pub fn install(blake3_hex: &str, base: usize) {
    if !larp_core::switch::on_default_true("LARP_POOL_WALK_GUARD") {
        tracing::info!("pool_walk: disabled (LARP_POOL_WALK_GUARD=0)");
        return;
    }
    let Some(s) = free_list::sites(blake3_hex) else {
        return;
    };
    let _ = SITES.set((s, base));
    for (f, hook, original) in [
        (s.from_head, fit_from_head as *const () as usize, &FROM_HEAD),
        (s.from_tail, fit_from_tail as *const () as usize, &FROM_TAIL),
    ] {
        match unsafe {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original)
        } {
            Ok(()) => tracing::debug!(
                "hook: pool free-list walk guard at title+{:#x}",
                f.rva
            ),
            Err(e) => tracing::warn!(
                "hook: pool free-list walk guard at title+{:#x} not placed: {e}",
                f.rva
            ),
        }
    }
}
