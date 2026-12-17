//! Preserves texture contents across title barriers to/from `LAYOUT_UNDEFINED`
//! (`LARP_KEEP_CONTENTS`, default ON).
//!
//! Console GPUs keep existing texture memory contents across `UNDEFINED`
//! layout barriers, whereas PC D3D12 drivers are permitted to discard or
//! corrupt uninitialized metadata/DCC when `LAYOUT_UNDEFINED` or `FLAG_DISCARD`
//! is passed. This module rewrites non-twinned `X -> UNDEFINED` barriers to
//! stay in `X` (without `FLAG_DISCARD`), rewrites `UNDEFINED -> Y` barriers to
//! transition from the tracked layout, and emits submit-time prelude barriers
//! if a list's first use assumed a different layout than the previously
//! submitted list left behind.

use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::barriers::{
    ACCESS_COMMON, ACCESS_NO_ACCESS, LAYOUT_COMMON, LAYOUT_UNDEFINED, SYNC_ALL, SYNC_NONE, Texture,
    WHOLE,
};
use crate::host::HostList;
use crate::resource::HostTexture;

pub(crate) const FLAG_DISCARD: u32 = 0x1;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::on_default_true("LARP_KEEP_CONTENTS");
        tracing::info!(
            on,
            "barriers: preserve texture contents across UNDEFINED layout transitions (LARP_KEEP_CONTENTS)"
        );
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Left {
    Twinned,
    Pooled,
    Undefined,
    Mixed,
    Used,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Candidate {
    No,
    Out,
    Into,
    Left(Left),
}

pub(crate) fn candidate(layout: [u32; 2], twinned: bool, pooled: bool) -> Candidate {
    let (from, to) = (layout[0] == LAYOUT_UNDEFINED, layout[1] == LAYOUT_UNDEFINED);
    if from == to {
        Candidate::No
    } else if twinned {
        Candidate::Left(Left::Twinned)
    } else if pooled {
        Candidate::Left(Left::Pooled)
    } else if from {
        Candidate::Out
    } else {
        Candidate::Into
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Known {
    Nothing,
    In(u32),
    Mixed,
}

fn range_names(sub: [u32; 6], shape: [u32; 3], index: u32) -> bool {
    let [mips, slices, planes] = shape.map(|n| n.max(1));
    let all = mips * slices * planes;
    if index >= all {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == u32::MAX || sub[0] == index;
    }
    let mip = index % mips;
    let slice = (index / mips) % slices;
    let plane = index / (mips * slices);
    mip >= sub[0]
        && mip < sub[0].saturating_add(sub[1])
        && slice >= sub[2]
        && slice < sub[2].saturating_add(sub[3])
        && plane >= sub[4]
        && plane < sub[4].saturating_add(sub[5])
}

pub(crate) fn subresources(shape: [u32; 3], sub: [u32; 6]) -> Vec<u32> {
    let [mips, slices, planes] = shape.map(|n| n.max(1));
    let all = mips * slices * planes;
    if sub[1] == 0 {
        return if sub[0] == u32::MAX {
            (0..all).collect()
        } else if sub[0] < all {
            vec![sub[0]]
        } else {
            Vec::new()
        };
    }
    let mut named = Vec::new();
    for plane in sub[4]..sub[4].saturating_add(sub[5]).min(planes) {
        for slice in sub[2]..sub[2].saturating_add(sub[3]).min(slices) {
            for mip in sub[0]..sub[0].saturating_add(sub[1]).min(mips) {
                named.push(mip + slice * mips + plane * mips * slices);
            }
        }
    }
    named
}

pub(crate) fn known(shape: [u32; 3], sub: [u32; 6], earlier: &[([u32; 6], u32)]) -> Known {
    if earlier.is_empty() {
        return Known::Nothing;
    }
    let mut first: Option<Option<u32>> = None;
    for index in subresources(shape, sub) {
        let here = earlier
            .iter()
            .rev()
            .find(|&&(s, _)| range_names(s, shape, index))
            .map(|&(_, layout)| layout);
        match first {
            None => first = Some(here),
            Some(seen) if seen == here => {}
            Some(_) => return Known::Mixed,
        }
    }
    match first {
        Some(None) => Known::Nothing,
        Some(Some(layout)) => Known::In(layout),
        None => Known::Mixed,
    }
}

fn layout_of(pieces: &[([u32; 6], u32)], shape: [u32; 3], index: u32) -> u32 {
    pieces
        .iter()
        .find(|&&(s, _)| range_names(s, shape, index))
        .map_or(LAYOUT_COMMON, |&(_, layout)| layout)
}

pub(crate) fn at_start(shape: [u32; 3], sub: [u32; 6], pieces: &[([u32; 6], u32)]) -> u32 {
    let mut one = None;
    for index in subresources(shape, sub) {
        let here = layout_of(pieces, shape, index);
        match one {
            None => one = Some(here),
            Some(seen) if seen == here => {}
            Some(_) => return LAYOUT_COMMON,
        }
    }
    match one {
        Some(layout) if layout != LAYOUT_UNDEFINED => layout,
        _ => LAYOUT_COMMON,
    }
}

pub(crate) fn moves(shape: [u32; 3], sub: [u32; 6], pieces: &[([u32; 6], u32)], to: u32) -> Vec<([u32; 6], u32)> {
    if let [(whole, layout)] = pieces
        && *whole == WHOLE
    {
        return if *layout == to { Vec::new() } else { vec![(sub, *layout)] };
    }
    subresources(shape, sub)
        .into_iter()
        .map(|index| ([index, 0, 0, 0, 0, 0], layout_of(pieces, shape, index)))
        .filter(|&(_, layout)| layout != to)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keep {
    Earlier(u32),
    Start(u32),
    Left(Left),
}

pub(crate) fn decide(known: Known, used: bool, start: impl FnOnce() -> u32) -> Keep {
    match known {
        Known::In(LAYOUT_UNDEFINED) => Keep::Left(Left::Undefined),
        Known::In(layout) => Keep::Earlier(layout),
        Known::Mixed => Keep::Left(Left::Mixed),
        Known::Nothing if used => Keep::Left(Left::Used),
        Known::Nothing => Keep::Start(start()),
    }
}

pub(crate) fn apply(barrier: &mut Texture, from: u32) {
    barrier.layout[0] = from;
    barrier.sync[0] = SYNC_ALL;
    barrier.access[0] = ACCESS_COMMON;
    barrier.flags &= !FLAG_DISCARD;
}

pub(crate) fn hold(barrier: &mut Texture) {
    barrier.layout[1] = barrier.layout[0];
    barrier.flags &= !FLAG_DISCARD;
}

const EARLIER: usize = 0;
const START: usize = 1;
const HELD: usize = 2;
const MOVED: usize = 3;
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn entries(
    list: &HostList,
    textures: &mut [Texture],
    says: &[(usize, bool)],
    copies: &[Arc<HostTexture>],
    candidates: &[Candidate],
) {
    if !on() {
        return;
    }
    let n = textures.len().min(says.len()).min(candidates.len());
    for (i, &cand) in candidates.iter().enumerate().take(n) {
        let at = says[i].0;
        match cand {
            Candidate::No | Candidate::Left(_) => continue,
            Candidate::Into => {
                hold(&mut textures[i]);
                COUNT[HELD].fetch_add(1, Relaxed);
                continue;
            }
            Candidate::Out => {}
        }
        let copy = &copies[at];
        let shape = copy.shape();
        let sub = textures[i].sub;
        let mut earlier = list.stated_of(copy);
        earlier.extend(
            textures[..i]
                .iter()
                .zip(&says[..i])
                .filter(|(_, s)| s.0 == at)
                .map(|(t, _)| (t.sub, t.layout[1])),
        );
        let known = known(shape, sub, &earlier);
        let used = known == Known::Nothing && list.used_texture(copy);
        match decide(known, used, || at_start(shape, sub, &copy.layouts())) {
            Keep::Earlier(from) => {
                apply(&mut textures[i], from);
                COUNT[EARLIER].fetch_add(1, Relaxed);
            }
            Keep::Start(from) => {
                list.kept_from_start(copy, sub, from, textures[i].flags);
                apply(&mut textures[i], from);
                COUNT[START].fetch_add(1, Relaxed);
            }
            Keep::Left(_) => {}
        }
    }
}

pub(crate) fn ahead(starts: &[(Arc<HostTexture>, [u32; 6], u32, u32)]) -> Vec<Texture> {
    use windows::core::Interface;
    let mut barriers = Vec::new();
    for (copy, sub, to, flags) in starts {
        for (range, from) in moves(copy.shape(), *sub, &copy.layouts(), *to) {
            barriers.push(onto(copy.texture.as_raw(), range, from, *to, *flags));
            COUNT[MOVED].fetch_add(1, Relaxed);
        }
        copy.stated(*sub, *to);
    }
    barriers
}

pub(crate) fn onto(resource: *mut core::ffi::c_void, sub: [u32; 6], from: u32, to: u32, flags: u32) -> Texture {
    let (sync, access, flags) = if from == LAYOUT_UNDEFINED {
        (SYNC_NONE, ACCESS_NO_ACCESS, flags)
    } else {
        (SYNC_ALL, ACCESS_COMMON, 0)
    };
    Texture {
        sync: [sync, SYNC_ALL],
        access: [access, ACCESS_COMMON],
        layout: [from, to],
        resource,
        sub,
        flags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_and_apply_strip_undefined_and_discard() {
        let mut t = Texture {
            sync: [SYNC_NONE, SYNC_ALL],
            access: [ACCESS_NO_ACCESS, ACCESS_COMMON],
            layout: [LAYOUT_UNDEFINED, 2],
            resource: std::ptr::null_mut(),
            sub: WHOLE,
            flags: FLAG_DISCARD,
        };
        apply(&mut t, LAYOUT_COMMON);
        assert_eq!(t.layout, [LAYOUT_COMMON, 2]);
        assert_eq!(t.sync[0], SYNC_ALL);
        assert_eq!(t.access[0], ACCESS_COMMON);
        assert_eq!(t.flags & FLAG_DISCARD, 0);

        let mut into = Texture {
            layout: [2, LAYOUT_UNDEFINED],
            flags: FLAG_DISCARD,
            ..t
        };
        hold(&mut into);
        assert_eq!(into.layout, [2, 2]);
        assert_eq!(into.flags & FLAG_DISCARD, 0);
    }

    #[test]
    fn moves_skips_matching_layout_and_emits_mismatch() {
        let shape = [2, 1, 1];
        assert!(moves(shape, WHOLE, &[(WHOLE, LAYOUT_COMMON)], LAYOUT_COMMON).is_empty());
        assert_eq!(
            moves(shape, WHOLE, &[(WHOLE, 2)], LAYOUT_COMMON),
            vec![(WHOLE, 2)]
        );
    }

    #[test]
    fn pooled_and_twinned_textures_are_left_untouched() {
        assert_eq!(
            candidate([LAYOUT_UNDEFINED, LAYOUT_COMMON], false, true),
            Candidate::Left(Left::Pooled)
        );
        assert_eq!(
            candidate([LAYOUT_COMMON, LAYOUT_UNDEFINED], false, true),
            Candidate::Left(Left::Pooled)
        );
        assert_eq!(
            candidate([LAYOUT_UNDEFINED, LAYOUT_COMMON], true, false),
            Candidate::Left(Left::Twinned)
        );
        assert_eq!(
            candidate([LAYOUT_UNDEFINED, LAYOUT_COMMON], false, false),
            Candidate::Out
        );
    }
}
