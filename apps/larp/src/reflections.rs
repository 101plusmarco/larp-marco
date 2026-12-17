//! Direct RT specular reflection resolve & specular lattice fix
//! (`LARP_RT_SPECULAR_FULL`, `LARP_SPEC_LATTICE_FIX`), plus `detach_borrowed`
//! teardown protection against double-free of borrowed tile lists on frame reset.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use larp_game::reflections::{self, DirectMode, Grid, ReflectionSites, detach_borrowed};

static TEARDOWN: AtomicUsize = AtomicUsize::new(0);
static LISTS: OnceLock<[[usize; 2]; 2]> = OnceLock::new();

unsafe fn detach_lists([first, second]: [[usize; 2]; 2]) {
    for layer in 0..3 {
        unsafe {
            let slots = first.map(|a| (a as *mut usize).add(layer));
            let original = slots.map(|p| p.read());
            let mut pair = original;
            detach_borrowed(
                &mut pair,
                second.map(|a| (a as *const usize).add(layer).read()),
            );
            if pair != original {
                for (p, value) in slots.into_iter().zip(pair) {
                    p.write(value);
                }
            }
        }
    }
}

extern "system" fn teardown() -> usize {
    unsafe {
        if let Some(lists) = LISTS.get() {
            detach_lists(*lists);
        }
        let original: extern "system" fn() -> usize =
            std::mem::transmute(TEARDOWN.load(Ordering::Acquire));
        original()
    }
}

fn selector(sites: &ReflectionSites, value: u8) -> Option<[u8; 7]> {
    let (at, [0x0F, 0x97, 0x05, a, b, c, d]) = sites.update else {
        return None;
    };
    let disp = i32::from_le_bytes([a, b, c, d]);
    let target = (at + 7).checked_add_signed(disp as isize)?;
    (target == sites.upscale).then_some([0xC6, 0x05, a, b, c, d, value])
}

unsafe fn place(
    base: usize,
    sites: &ReflectionSites,
    is_series_x: bool,
    mode: DirectMode,
) -> Result<(), &'static str> {
    if LISTS.get().is_some() {
        return Err("reflection grid already installed");
    }
    let shifts = sites.shifts.map(|rva| (base + rva) as *mut [u32; 3]);
    let upscale = (base + sites.upscale) as *mut u8;
    let current = unsafe {
        Grid {
            shifts: shifts.map(|p| p.read()),
            upscale: upscale.read(),
        }
    };
    let grid = current
        .direct(is_series_x, mode)
        .ok_or("unsupported console or grid")?;
    let (at, old) = sites.update;
    let new = selector(sites, grid.upscale).ok_or("unknown selector store")?;
    if unsafe { ((base + at) as *const [u8; 7]).read() } != old {
        return Err("selector store changed");
    }
    let f = sites.teardown;
    unsafe {
        larp_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            teardown as *const () as usize,
            &TEARDOWN,
        )
        .map_err(|_| "tile list teardown unavailable")?;
        larp_loader::patch(base + at, &old, &new).map_err(|_| "selector unavailable")?;
        LISTS.get_or_init(|| sites.lists.map(|row| row.map(|rva| base + rva)));
        if grid.shifts != current.shifts {
            for (dst, row) in shifts.into_iter().zip(grid.shifts) {
                dst.write(row);
            }
        }
        upscale.write(grid.upscale);
    }
    Ok(())
}

pub fn install(blake3_hex: &str, base: usize, is_series_x: bool) {
    let full = std::env::var("LARP_RT_SPECULAR_FULL").ok();
    let fix = std::env::var("LARP_SPEC_LATTICE_FIX").ok();
    // Enable AllLevels when LARP_RT_SPECULAR_FULL=1, or FixedUltra when LARP_SPEC_LATTICE_FIX=1.
    let mode = DirectMode::for_start(
        full.as_deref(),
        fix.as_deref(),
        larp_core::switch::on("LARP_SPEC_LATTICE_FIX"),
    );
    let Some(mode) = mode else {
        return;
    };
    let Some(sites) = reflections::sites(blake3_hex) else {
        return;
    };
    match unsafe { place(base, &sites, is_series_x, mode) } {
        Ok(()) => tracing::info!(
            ?mode,
            "reflections: direct RT specular resolve active (LARP_RT_SPECULAR_FULL / LARP_SPEC_LATTICE_FIX)"
        ),
        Err(why) => tracing::warn!(why, "reflections: keeping title grid"),
    }
}
