//! Optional forced anisotropic filtering override (`LARP_ANISOTROPY`).
//!
//! Upgrades trilinear (`MIN_MAG_MIP_LINEAR`) and existing anisotropic samplers
//! with multiple mip levels (`MaxLOD > MinLOD`) to at least the requested tap
//! count (`2`, `4`, `8`, or `16`). Can also be changed at runtime via [`set`],
//! taking effect at the next present by remaking live sampler descriptors.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FILTER_ANISOTROPIC, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_SAMPLER_DESC,
};

pub const SWITCH: &str = "LARP_ANISOTROPY";
pub const WORDS: [&str; 5] = ["auto", "2", "4", "8", "16"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    #[default]
    Auto,
    X2,
    X4,
    X8,
    X16,
}

impl Level {
    pub const ALL: [Level; 5] = [Level::Auto, Level::X2, Level::X4, Level::X8, Level::X16];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn word(self) -> &'static str {
        WORDS[self.index()]
    }

    pub fn of_word(word: &str) -> Option<Level> {
        Level::ALL
            .into_iter()
            .find(|l| l.word().eq_ignore_ascii_case(word.trim()))
    }

    pub fn taps(self) -> u32 {
        match self {
            Level::Auto => 0,
            Level::X2 => 2,
            Level::X4 => 4,
            Level::X8 => 8,
            Level::X16 => 16,
        }
    }

    fn of_index(i: u8) -> Level {
        Level::ALL.get(usize::from(i)).copied().unwrap_or_default()
    }
}

fn forced_of(value: Option<&str>) -> Option<Level> {
    let value = value?.trim();
    if value == "0" {
        return Some(Level::Auto);
    }
    Level::of_word(value)
}

pub fn forced() -> Option<Level> {
    static FORCED: OnceLock<Option<Level>> = OnceLock::new();
    *FORCED.get_or_init(|| {
        let value = std::env::var(SWITCH).ok().filter(|v| !v.trim().is_empty());
        let forced = forced_of(value.as_deref());
        match (&value, forced) {
            (Some(v), None) => {
                tracing::warn!(
                    "anisotropic filtering: {SWITCH}={v} is none of auto, 2, 4, 8, 16 or 0; ignoring"
                );
            }
            (_, Some(level)) => {
                tracing::info!(level = level.word(), "anisotropic filtering: fixed by {SWITCH}");
            }
            _ => {}
        }
        forced
    })
}

static SETTING: AtomicU8 = AtomicU8::new(0);
static IN_FORCE: AtomicU8 = AtomicU8::new(0);

pub fn set(level: Level) {
    let before = Level::of_index(SETTING.swap(level.index() as u8, Ordering::SeqCst));
    if before != level {
        match forced() {
            Some(fixed) => tracing::info!(
                asked = level.word(),
                kept = fixed.word(),
                "anisotropic filtering: {SWITCH} fixes the level"
            ),
            None => tracing::info!(
                level = level.word(),
                "anisotropic filtering: queued for next present"
            ),
        }
    }
}

pub fn setting() -> Level {
    Level::of_index(SETTING.load(Ordering::Relaxed))
}

pub fn wanted() -> Level {
    forced().unwrap_or_else(setting)
}

pub fn in_force() -> Level {
    Level::of_index(IN_FORCE.load(Ordering::SeqCst))
}

pub(crate) fn presented() {
    let wanted = wanted();
    if wanted == in_force() {
        return;
    }
    let before = Level::of_index(IN_FORCE.swap(wanted.index() as u8, Ordering::SeqCst));
    let remade = crate::descriptor::remake_samplers();
    tracing::info!(
        from = before.word(),
        to = wanted.word(),
        remade,
        "anisotropic filtering: updated live sampler descriptors"
    );
}

pub(crate) fn host_sampler(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    // Respect env override even before the first present so boot-time samplers
    // already get the requested tap count without waiting for a remake pass.
    let active = in_force();
    let level = if active == Level::Auto {
        forced().unwrap_or(Level::Auto)
    } else {
        active
    };
    force(desc, level)
}

pub fn force(desc: D3D12_SAMPLER_DESC, level: Level) -> D3D12_SAMPLER_DESC {
    let taps = level.taps();
    let levels = desc.MaxLOD > desc.MinLOD;
    if taps == 0 || !levels {
        return desc;
    }
    let mut out = desc;
    if desc.Filter == D3D12_FILTER_ANISOTROPIC {
        out.MaxAnisotropy = desc.MaxAnisotropy.clamp(1, 16).max(taps);
    } else if desc.Filter == D3D12_FILTER_MIN_MAG_MIP_LINEAR {
        out.Filter = D3D12_FILTER_ANISOTROPIC;
        out.MaxAnisotropy = taps;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::D3D12_FILTER_MIN_MAG_MIP_POINT;

    #[test]
    fn force_upgrades_trilinear_and_aniso_with_mips_only() {
        let trilinear = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            MaxAnisotropy: 1,
            MinLOD: 0.0,
            MaxLOD: 12.0,
            ..Default::default()
        };
        let upgraded = force(trilinear, Level::X16);
        assert_eq!(upgraded.Filter, D3D12_FILTER_ANISOTROPIC);
        assert_eq!(upgraded.MaxAnisotropy, 16);

        let single_mip = D3D12_SAMPLER_DESC { MaxLOD: 0.0, ..trilinear };
        assert_eq!(force(single_mip, Level::X16).Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);

        let point = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
            ..trilinear
        };
        assert_eq!(force(point, Level::X16).Filter, D3D12_FILTER_MIN_MAG_MIP_POINT);

        let existing_aniso = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_ANISOTROPIC,
            MaxAnisotropy: 8,
            ..trilinear
        };
        assert_eq!(force(existing_aniso, Level::X4).MaxAnisotropy, 8);
        assert_eq!(force(existing_aniso, Level::X16).MaxAnisotropy, 16);
    }

    #[test]
    fn forced_of_parses_levels_and_zero() {
        assert_eq!(forced_of(Some("16")), Some(Level::X16));
        assert_eq!(forced_of(Some("auto")), Some(Level::Auto));
        assert_eq!(forced_of(Some("0")), Some(Level::Auto));
        assert_eq!(forced_of(Some("32")), None);
    }
}
