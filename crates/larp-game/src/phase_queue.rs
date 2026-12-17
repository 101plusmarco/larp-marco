//! Per-build subrender phase queue layout and seeded weights for dynamic
//! longest-processing-time (LPT) reordering and critical-phase priority boost.

use crate::mips::CallSite;

#[derive(Debug, Clone, Copy)]
pub struct PhaseQueue {
    pub wave_lock: CallSite,
    pub wake: CallSite,
    pub pick_lock: CallSite,
    pub run: CallSite,
    pub queue_lock: usize,
    pub set_event: usize,
    pub run_task: usize,
    pub ring: usize,
    pub ring_len: usize,
    pub ring_write: usize,
    pub ring_read: usize,
    pub ring_count: usize,
    pub phase_wait: usize,
    pub phase_function: usize,
    pub phase_id: usize,
    pub lighting: usize,
    pub rt_bvh: (usize, u32),
    pub weights: &'static [(usize, u32)],
    pub weights_by_id: &'static [(usize, u32, u32)],
}

const KNOWN_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const WEIGHTS_1_0_2_1: &[(usize, u32)] = &[
    (0x15B4AA0, 23000),
    (0x1258AD0, 10000),
    (0xF08D20, 9500),
    (0x93CD10, 7900),
    (0xDC0120, 5900),
    (0xFD2D80, 5700),
    (0x4ADB60, 4100),
    (0x111C540, 3700),
    (0x1353D40, 3600),
    (0xD3AC60, 3400),
    (0xC02530, 3000),
    (0x1304DD0, 2800),
    (0x47DF60, 2500),
    (0x11CE190, 2500),
    (0x107CBB0, 2400),
    (0x11544B0, 2200),
    (0x122D9C0, 2000),
    (0xD01B10, 1900),
    (0x657280, 1400),
];

const WEIGHTS_BY_ID_1_0_2_1: &[(usize, u32, u32)] = &[
    (0x111C540, 25, 9200),
    (0x111C540, 24, 6200),
    (0x47DF60, 84, 5500),
];

const QUEUE_1_0_2_1: PhaseQueue = PhaseQueue {
    wave_lock: CallSite {
        rva: 0x43C3B41,
        bytes: [0xE8, 0xFA, 0x7A, 0xAD, 0x00],
    },
    wake: CallSite {
        rva: 0x43C407A,
        bytes: [0xE8, 0xB1, 0x18, 0xC4, 0xFB],
    },
    pick_lock: CallSite {
        rva: 0x43C42AC,
        bytes: [0xE8, 0x8F, 0x73, 0xAD, 0x00],
    },
    run: CallSite {
        rva: 0x43C430F,
        bytes: [0xE8, 0x5C, 0x00, 0x00, 0x00],
    },
    queue_lock: 0x4E9B640,
    set_event: 0x5930,
    run_task: 0x43C4370,
    ring: 0x9C3BA30,
    ring_len: 128,
    ring_write: 0x9C3BE48,
    ring_read: 0x9C3BE4C,
    ring_count: 0x9C3BE50,
    phase_wait: 0x0,
    phase_function: 0x8,
    phase_id: 0x1C,
    lighting: 0x15B4AA0,
    rt_bvh: (0x93CD10, 78),
    weights: WEIGHTS_1_0_2_1,
    weights_by_id: WEIGHTS_BY_ID_1_0_2_1,
};

pub fn for_image(blake3_hex: &str) -> Option<&'static PhaseQueue> {
    KNOWN_BUILD
        .eq_ignore_ascii_case(blake3_hex)
        .then_some(&QUEUE_1_0_2_1)
}
