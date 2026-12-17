//! 3D volume texture mip slice-group addressing (`LARP_VOLUME_MIPS`, default ON).
//!
//! Console 3D tiled textures group `block[2]` depth slices together per
//! `slice_size` stride. Computing per-group byte spans and depth-plane slices
//! lets streamed/partial mip reads detile and upload individual 3D depth groups
//! instead of rejecting every partial 3D read.

use larp_formats::texture::{Dimension, Layout};

pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on_default_true("LARP_VOLUME_MIPS"))
}

pub(crate) fn active(layout: &Layout) -> bool {
    layout.desc.dimension == Dimension::Tex3d && enabled()
}

pub(crate) fn groups(layout: &Layout, level: u32) -> u32 {
    if layout.desc.dimension != Dimension::Tex3d {
        layout.slices
    } else if enabled() {
        layout.subresource_depth(level).div_ceil(layout.block[2].max(1))
    } else {
        1
    }
}

pub(crate) fn planes(layout: &Layout, level: u32, group: u32) -> (u32, u32) {
    let step = layout.block[2].max(1);
    let z = group * step;
    (z, layout.subresource_depth(level).saturating_sub(z).min(step))
}

pub(crate) fn span(layout: &Layout, level: u32, group: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(group) * layout.slice_size + m.offset;
    let extent = if m.tail.is_some() {
        layout.alignment
    } else {
        u64::from(m.pitch)
            * u64::from(m.rows)
            * u64::from(layout.desc.element_bytes)
            * u64::from(layout.block[2].max(1))
    };
    (start, start + extent)
}

pub(crate) fn runs(layout: &Layout, first: u32) -> Vec<(u64, u64)> {
    (0..groups(layout, first))
        .map(|group| {
            let last = (first..layout.desc.mips)
                .rev()
                .find(|&level| group < groups(layout, level))
                .unwrap_or(first);
            let start = span(layout, last, group).0;
            let end = span(layout, first, group).1;
            (start, end.saturating_sub(start))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_formats::texture::{Desc, Swizzle};

    #[test]
    fn volume_groups_and_planes_cover_all_depth_slices() {
        let desc = Desc {
            dimension: Dimension::Tex3d,
            width: 32,
            height: 32,
            depth: 16,
            mips: 4,
            samples: 1,
            element_bytes: 4,
            block: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        let layout = Layout::new(&desc).expect("valid 3D layout");
        let g0 = groups(&layout, 0);
        assert!(g0 >= 1);
        let covered: u32 = (0..g0).map(|g| planes(&layout, 0, g).1).sum();
        assert_eq!(covered, 16);
        let r = runs(&layout, 1);
        assert_eq!(r.len(), groups(&layout, 1) as usize);
        assert!(r.iter().all(|&(_, len)| len > 0));
    }
}
