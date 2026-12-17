//! AMD-gated DXIL emission profile (`AmdProfile`):
//! - `SCALAR`: wrap vector-sourced pixel heap indices in `waveReadLaneFirst`
//! - `LEAVE`: RDNA2 early-exit discard form
//! - `COHERENT`: mark compute UAVs globally coherent when a barrier orders
//!   stores and loads/atomics across threads.
//!
//! Default is `AmdProfile(0)` (all bits off on NVIDIA and Intel).

use super::bitcode::{Attr, Md, V};
use super::shader::{Shader, flags};
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AmdProfile(u8);

impl AmdProfile {
    const SCALAR: u8 = 1;
    const LEAVE: u8 = 2;
    const COHERENT: u8 = 4;

    pub fn select(vendor: u32, device: u32, scalar: bool, leave: bool, coherent: bool) -> Self {
        let rdna2 = matches!(device, 0x73a0..=0x73ff | 0x7420..=0x743f);
        if vendor != 0x1002 || !(rdna2 || matches!(device, 0x7440..=0x74ff | 0x7540..=0x75ff)) {
            return Self::default();
        }
        let mut bits = 0;
        if scalar {
            bits |= Self::SCALAR;
        }
        if rdna2 && leave {
            bits |= Self::LEAVE;
        }
        if coherent {
            bits |= Self::COHERENT;
        }
        Self(bits)
    }

    pub fn key(self) -> u8 {
        self.0
    }

    pub(super) fn scalar(self) -> bool {
        self.0 & Self::SCALAR != 0
    }

    #[allow(dead_code)]
    pub(super) fn leave(self) -> bool {
        self.0 & Self::LEAVE != 0
    }

    pub(super) fn coherent(self) -> bool {
        self.0 & Self::COHERENT != 0
    }
}

static ACTIVE: AtomicU8 = AtomicU8::new(0);

pub fn set_amd_profile(profile: AmdProfile) {
    ACTIVE.store(profile.0, Ordering::Relaxed);
}

pub fn amd_profile() -> AmdProfile {
    #[cfg(test)]
    if let Some(p) = TEST.get() {
        return p;
    }
    AmdProfile(ACTIVE.load(Ordering::Relaxed))
}

#[cfg(test)]
thread_local! {
    static TEST: std::cell::Cell<Option<AmdProfile>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
#[allow(dead_code)]
pub(super) fn on<R>(p: AmdProfile, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<AmdProfile>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST.set(self.0);
        }
    }
    let _restore = Restore(TEST.replace(Some(p)));
    f()
}

pub(super) fn heap_index(
    shader: &mut Shader,
    block: usize,
    index: V,
    sampler: bool,
    nonuniform: bool,
) -> V {
    if !shader.pixel || sampler || nonuniform || !shader.m.vector_slot(index) {
        return index;
    }
    shader.flags |= flags::WAVE_OPS;
    shader.op(
        block,
        "waveReadLaneFirst.i32",
        Attr::NoUnwind,
        shader.t.i32,
        118,
        &[index],
    )
}

pub(super) fn cohere(shader: &mut Shader) -> bool {
    shader.threads.is_some() && shader.mesh.is_none() && shader.m.coherent_uavs()
}

pub(super) fn root_flags(shader: &mut Shader, mut fields: Vec<Option<Md>>) -> Vec<Option<Md>> {
    let yes = shader.m.bool(true);
    fields[7] = Some(shader.m.md_value(yes));
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_amd_vendor_always_selects_default_zero_profile() {
        assert_eq!(AmdProfile::select(0x10DE, 0x2684, true, true, true).key(), 0);
        assert_eq!(AmdProfile::select(0x8086, 0x56A0, true, true, true).key(), 0);
        let rdna2 = AmdProfile::select(0x1002, 0x73BF, true, true, true);
        assert!(rdna2.scalar() && rdna2.leave() && rdna2.coherent());
        let rdna3 = AmdProfile::select(0x1002, 0x744C, true, true, true);
        assert!(rdna3.scalar() && !rdna3.leave() && rdna3.coherent());
    }
}
