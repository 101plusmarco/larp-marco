//! Direct RT specular reflection resolve & specular lattice fix offsets.

#[derive(Debug, Clone, Copy)]
pub struct FnSite {
    pub rva: usize,
    pub entry: &'static [u8],
    pub rip_relative: &'static [usize],
}

#[derive(Debug, Clone, Copy)]
pub struct ReflectionSites {
    pub shifts: [usize; 4],
    pub upscale: usize,
    pub update: (usize, [u8; 7]),
    pub teardown: FnSite,
    pub lists: [[usize; 2]; 2],
}

const KNOWN_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const SITES: ReflectionSites = ReflectionSites {
    shifts: [0x6B4_D780, 0x6B4_D880, 0x6B4_D980, 0x6B4_DA80],
    upscale: 0x6B4_DF58,
    update: (0x15E_B674, [0x0F, 0x97, 0x05, 0xDD, 0x28, 0x56, 0x05]),
    teardown: FnSite {
        rva: 0x358_D170,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    lists: [[0x876_E640, 0x876_E660], [0x876_E680, 0x876_E6A0]],
};

pub fn sites(blake3_hex: &str) -> Option<ReflectionSites> {
    KNOWN_BUILD
        .eq_ignore_ascii_case(blake3_hex)
        .then_some(SITES)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectMode {
    FixedUltra,
    AllLevels,
}

impl DirectMode {
    pub fn for_start(full: Option<&str>, fix: Option<&str>, fixed_ultra: bool) -> Option<Self> {
        if full.map(str::trim) == Some("1") {
            Some(Self::AllLevels)
        } else if fixed_ultra && fix.map(str::trim) != Some("0") {
            Some(Self::FixedUltra)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub shifts: [[u32; 3]; 4],
    pub upscale: u8,
}

impl Grid {
    pub fn direct(self, is_series_x: bool, mode: DirectMode) -> Option<Self> {
        if !is_series_x
            || self.upscale != 1
            || self.shifts != [[1; 3], [1; 3], [1; 3], [0; 3]]
        {
            return None;
        }
        let shifts = match mode {
            DirectMode::FixedUltra => self.shifts,
            DirectMode::AllLevels => [self.shifts[3]; 4],
        };
        Some(Self { shifts, upscale: 0 })
    }
}

pub fn detach_borrowed(first: &mut [usize; 2], second: [usize; 2]) {
    if *first == second {
        *first = [0; 2];
    }
}
