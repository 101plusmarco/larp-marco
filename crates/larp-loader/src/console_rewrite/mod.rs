//! Load-time static rewriting of console-only CPU instructions (`clzero`,
//! `clzero` loops, immediate & register `insertq`, `monitorx`, and `mwaitx`).
//!
//! Scans mapped executable sections using `.pdata` unwind bounds and `.reloc`
//! tables before title code executes, replacing instructions absent on the host
//! CPU with native stubs (SSE `movdqa` loops, Intel `UMWAIT` when `WAITPKG` is
//! present, or TEB cache-line-hash polling) to eliminate runtime VEH `#UD`
//! overhead.

mod scan;
mod stubs;

use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use larp_pe::ImageInfo;
use scan::{Class, Image, Kind, Plan, Section, Site};
use stubs::Wait;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TlsAlloc};

const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const SCN_MEM_READ: u32 = 0x4000_0000;
pub(crate) const TRAPPED_LEN: usize = 64;
const TEB_TLS_SLOTS: u32 = 0x1480;
const EXCEPTION_DIRECTORY: usize = 3;
const RELOCATION_DIRECTORY: usize = 5;
const DIR64: u16 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InsnMode {
    Auto,
    Rewrite,
    Emulate,
    Off,
}

impl InsnMode {
    fn get() -> InsnMode {
        static INSN_MODE: OnceLock<InsnMode> = OnceLock::new();
        *INSN_MODE.get_or_init(|| match std::env::var("LARP_CONSOLE_INSN").as_deref() {
            Err(_) | Ok("" | "auto") => InsnMode::Auto,
            Ok("rewrite") => InsnMode::Rewrite,
            Ok("emulate") => InsnMode::Emulate,
            Ok("off") => InsnMode::Off,
            Ok(other) => {
                tracing::warn!(
                    "LARP_CONSOLE_INSN={other}: expected auto, rewrite, emulate, or off; using auto"
                );
                InsnMode::Auto
            }
        })
    }

    fn name(self) -> &'static str {
        match self {
            InsnMode::Auto => "auto",
            InsnMode::Rewrite => "rewrite",
            InsnMode::Emulate => "emulate",
            InsnMode::Off => "off",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct HostCpu {
    sse4a: bool,
    clzero: bool,
    monitorx: bool,
    waitpkg: bool,
}

impl HostCpu {
    fn get() -> HostCpu {
        use std::arch::x86_64::{__cpuid, __cpuid_count};
        let extended = __cpuid(0x8000_0000).eax;
        let ecx1 = if extended >= 0x8000_0001 {
            __cpuid(0x8000_0001).ecx
        } else {
            0
        };
        let ebx8 = if extended >= 0x8000_0008 {
            __cpuid(0x8000_0008).ebx
        } else {
            0
        };
        let ecx7 = if __cpuid(0).eax >= 7 {
            __cpuid_count(7, 0).ecx
        } else {
            0
        };
        HostCpu {
            sse4a: ecx1 & 1 << 6 != 0,
            clzero: ebx8 & 1 != 0,
            monitorx: ecx1 & 1 << 29 != 0,
            waitpkg: ecx7 & 1 << 5 != 0,
        }
    }

    fn has(self, class: Class) -> bool {
        match class {
            Class::Insertq => self.sse4a,
            Class::Clzero => self.clzero,
            Class::Wait => self.monitorx,
        }
    }

    fn list_features(self) -> String {
        let say = |has: bool, name: &str| {
            if has {
                name.to_owned()
            } else {
                format!("no {name}")
            }
        };
        [
            say(self.sse4a, "sse4a"),
            say(self.clzero, "clzero"),
            say(self.monitorx, "monitorx"),
            say(self.waitpkg, "waitpkg"),
        ]
        .join(", ")
    }

    fn pick_wait(self) -> Wait {
        if self.waitpkg {
            return Wait::Umwait { cap: umwait_cap() };
        }
        static POLL_SLOTS: OnceLock<Option<(u32, u32)>> = OnceLock::new();
        let slots = *POLL_SLOTS.get_or_init(|| {
            let slot = || {
                let index = unsafe { TlsAlloc() };
                (index < 64).then(|| TEB_TLS_SLOTS + 8 * index)
            };
            Some((slot()?, slot()?))
        });
        match slots {
            Some((address, hash)) => Wait::Poll { address, hash },
            None => Wait::Pause,
        }
    }
}

fn umwait_cap() -> u32 {
    static UMWAIT_CAP: OnceLock<u32> = OnceLock::new();
    *UMWAIT_CAP.get_or_init(|| {
        let Ok(text) = std::env::var("LARP_UMWAIT_TICKS") else {
            return stubs::UMWAIT_TICKS;
        };
        match umwait_ticks(&text) {
            Some(cap) => {
                tracing::info!(
                    "console instructions: rewritten mwaitx uses umwait up to {cap} TSC ticks (LARP_UMWAIT_TICKS)"
                );
                cap
            }
            None => {
                tracing::warn!(
                    "LARP_UMWAIT_TICKS={text}: invalid u32 tick count; using {}",
                    stubs::UMWAIT_TICKS
                );
                stubs::UMWAIT_TICKS
            }
        }
    })
}

fn umwait_ticks(text: &str) -> Option<u32> {
    let text = text.trim();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

struct Trapped {
    at: u64,
    bytes: [u8; TRAPPED_LEN],
}

static TRAPPED: [AtomicPtr<Vec<Trapped>>; 16] = [const { AtomicPtr::new(null_mut()) }; 16];

#[allow(dead_code)]
pub(crate) fn trapped(rip: u64) -> Option<&'static [u8; TRAPPED_LEN]> {
    for slot in &TRAPPED {
        let list = slot.load(Ordering::Acquire);
        if list.is_null() {
            return None;
        }
        if let Some(t) = unsafe { &*list }.iter().find(|t| t.at == rip) {
            return Some(&t.bytes);
        }
    }
    None
}

fn publish_traps(list: Vec<Trapped>) -> bool {
    let list = Box::into_raw(Box::new(list));
    for slot in &TRAPPED {
        if slot
            .compare_exchange(null_mut(), list, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return true;
        }
    }
    drop(unsafe { Box::from_raw(list) });
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Fate {
    Native,
    Trap,
    Rewrite(Plan),
    Left(&'static str),
}

unsafe fn view_image<'a>(base: usize, info: &ImageInfo) -> Image<'a> {
    let sections = info
        .sections
        .iter()
        .filter(|s| s.characteristics & SCN_MEM_READ != 0)
        .map(|s| {
            let len = if s.virtual_size != 0 {
                s.virtual_size
            } else {
                s.file_size
            };
            Section {
                rva: s.rva,
                bytes: unsafe {
                    std::slice::from_raw_parts((base + s.rva as usize) as *const u8, len as usize)
                },
                execute: s.characteristics & SCN_MEM_EXECUTE != 0,
            }
        })
        .collect();
    let mut image = Image {
        base: base as u64,
        sections,
        functions: Vec::new(),
        absolute: Vec::new(),
    };
    let directory = |index: usize| unsafe {
        let header = base + (((base + 0x3C) as *const u32).read_unaligned() as usize);
        let optional = header + 24;
        let count = ((optional + 108) as *const u32).read_unaligned() as usize;
        (index < count).then(|| {
            let entry = (optional + 112 + 8 * index) as *const [u32; 2];
            entry.read_unaligned()
        })
    };
    if let Some([rva, size]) = directory(EXCEPTION_DIRECTORY)
        && let Some(table) = image.bytes(rva, size as usize)
    {
        let word = |c: &[u8], i: usize| u32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
        image.functions = table
            .chunks_exact(12)
            .map(|c| (word(c, 0), word(c, 4), word(c, 8)))
            .collect();
        image.functions.sort_unstable();
    }
    if let Some([rva, size]) = directory(RELOCATION_DIRECTORY)
        && let Some(blocks) = image.bytes(rva, size as usize)
    {
        let mut at = 0;
        while let Some(head) = blocks.get(at..at + 8) {
            let page = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
            let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
            if len < 8 {
                break;
            }
            for e in blocks.get(at + 8..at + len).unwrap_or(&[]).chunks_exact(2) {
                let e = u16::from_le_bytes([e[0], e[1]]);
                if e >> 12 == DIR64 {
                    image.absolute.push(page + u32::from(e & 0xFFF));
                }
            }
            at += len;
        }
    }
    image
}

/// Scans `base` and statically rewrites console-only instructions lacking on the
/// host CPU into native stubs.
///
/// # Safety
/// `base` is the mapped image described by `info`, and none of its code is running yet.
pub(crate) unsafe fn apply(base: usize, info: &ImageInfo, name: &str) {
    let mode = InsnMode::get();
    let main = !info.is_dll();
    if mode == InsnMode::Off {
        if main {
            tracing::info!("console instructions: LARP_CONSOLE_INSN=off (static rewrite disabled)");
        }
        return;
    }
    let started = std::time::Instant::now();
    let image = unsafe { view_image(base, info) };
    let scan = scan::find_sites(&image);
    if scan.sites.is_empty() && !main {
        return;
    }
    let host = HostCpu::get();
    let needs_wait = scan.sites.iter().any(|s| s.kind.class() == Class::Wait)
        && match mode {
            InsnMode::Rewrite => true,
            InsnMode::Auto => !host.monitorx,
            _ => false,
        };
    let wait = if needs_wait {
        host.pick_wait()
    } else {
        Wait::Pause
    };
    let mut fates = fates(&image, &scan, mode, host, wait);
    unsafe {
        apply_rewrites(&image, &scan, &mut fates, wait, info.size_of_image as usize);
        trap(&image, &scan, &mut fates);
    }

    let count = |f: &dyn Fn(&Site, &Fate) -> bool| {
        scan.sites
            .iter()
            .zip(&fates)
            .filter(|(s, x)| f(s, x))
            .count()
    };
    let rewritten =
        |class: Class| count(&|s, x| s.kind.class() == class && matches!(x, Fate::Rewrite(_)));
    let (insertq, clzero, waits) = (
        rewritten(Class::Insertq),
        rewritten(Class::Clzero),
        rewritten(Class::Wait),
    );
    let native = count(&|_, x| *x == Fate::Native);
    let trapped = count(&|_, x| *x == Fate::Trap);
    let refused = count(&|_, x| matches!(x, Fate::Left(_)));
    for (site, fate) in scan.sites.iter().zip(&fates) {
        if let Fate::Left(why) = fate {
            tracing::debug!(
                image = name,
                "console instructions: {} at +{:#x} left to VEH emulator: {why}",
                site.kind.name(),
                site.rva
            );
        }
    }
    let wait_name = match wait {
        _ if waits == 0 => "none",
        Wait::Umwait { .. } => "umwait",
        Wait::Poll { .. } => "pause+line-poll",
        Wait::Pause => "pause",
    };
    tracing::info!(
        image = name,
        mode = mode.name(),
        host = %host.list_features(),
        native,
        trapped,
        refused,
        wait = wait_name,
        ms = started.elapsed().as_millis() as u64,
        "console instructions: {} sites rewritten (insertq {insertq}, clzero {clzero}, monitorx/mwaitx {waits}), {} left to emulator",
        insertq + clzero + waits,
        trapped + refused
    );
}

fn fates(
    image: &Image<'_>,
    scan: &scan::Scan,
    mode: InsnMode,
    host: HostCpu,
    wait: Wait,
) -> Vec<Fate> {
    let mut fates: Vec<Fate> = scan
        .sites
        .iter()
        .map(|site| match mode {
            InsnMode::Emulate => Fate::Trap,
            InsnMode::Auto if host.has(site.kind.class()) => Fate::Native,
            _ => match scan::plan_site(scan, site, wait == Wait::Pause) {
                Ok(plan) => Fate::Rewrite(plan),
                Err(why) => Fate::Left(why),
            },
        })
        .collect();
    refuse_entered(image, scan, &mut fates);
    fates
}

fn refuse_entered(image: &Image<'_>, scan: &scan::Scan, fates: &mut [Fate]) {
    let mut inner = Vec::new();
    for (site, fate) in scan.sites.iter().zip(fates.iter_mut()) {
        let Fate::Rewrite(plan) = fate else { continue };
        if !matches!(plan, Plan::Loop { .. } | Plan::Moved { .. }) {
            continue;
        }
        let region = &scan.regions[site.region];
        match scan::region_movable(image, region, site.rva) {
            Ok(()) => inner.extend(plan.inner(site, region)),
            Err(why) => *fate = Fate::Left(why),
        }
    }
    inner.sort_unstable();
    inner.dedup();
    let entered = scan::find_entered(image, &inner);
    if entered.is_empty() {
        return;
    }
    for (site, fate) in scan.sites.iter().zip(fates.iter_mut()) {
        let Fate::Rewrite(plan) = fate else { continue };
        let region = &scan.regions[site.region];
        if plan
            .inner(site, region)
            .iter()
            .any(|at| entered.binary_search(at).is_ok())
        {
            *fate = Fate::Left("branch or table may enter moved instructions");
        }
    }
}

fn stub_code(site: &Site, plan: &Plan, wait: Wait) -> Option<stubs::StubCode> {
    match (plan, site.kind) {
        (Plan::Nop, _) => None,
        (Plan::Loop { limit, .. }, _) => stubs::clzero_loop(*limit),
        (
            _,
            Kind::InsertqImmediate {
                dst,
                src,
                len,
                index,
            },
        ) => Some(stubs::insertq_immediate(dst, src, len, index)),
        (_, Kind::InsertqRegister { dst, src }) => Some(stubs::insertq_register(dst, src)),
        (Plan::Moved { keep_flags, .. }, Kind::Clzero { addr32 }) => {
            Some(stubs::clzero_line(addr32, *keep_flags))
        }
        (_, Kind::Clzero { addr32 }) => Some(stubs::clzero_line(addr32, true)),
        (_, Kind::Monitorx { addr32 }) => stubs::monitorx(wait, addr32),
        (_, Kind::Mwaitx) => Some(stubs::mwaitx(wait)),
    }
}

unsafe fn apply_rewrites(
    image: &Image<'_>,
    scan: &scan::Scan,
    fates: &mut [Fate],
    wait: Wait,
    size: usize,
) {
    struct Stub {
        site: usize,
        code: stubs::StubCode,
        moved: Vec<u32>,
        end: u32,
        at: usize,
    }
    let mut built = Vec::new();
    let mut total = 0usize;
    for (i, (site, fate)) in scan.sites.iter().zip(fates.iter_mut()).enumerate() {
        let Fate::Rewrite(plan) = fate else { continue };
        let Some(code) = stub_code(site, plan, wait) else {
            continue;
        };
        let moved = match plan {
            Plan::Moved { moved, .. } => moved.clone(),
            _ => Vec::new(),
        };
        let Some(moved_len) = moved
            .iter()
            .map(|&rva| scan::moved_len(image, rva))
            .sum::<Option<usize>>()
        else {
            *fate = Fate::Left("instruction to move cannot be decoded");
            continue;
        };
        let at = total;
        total = (total + code.bytes.len() + moved_len + 5).next_multiple_of(16);
        built.push(Stub {
            site: i,
            code,
            moved,
            end: plan.end(site),
            at,
        });
    }
    let block = if built.is_empty() {
        None
    } else {
        crate::tls::near_block(image.base as usize, size, total)
            .inspect_err(|e| tracing::warn!("console instructions: no room for stubs: {e:#}"))
            .ok()
            .map(|p| p as usize)
    };
    let mut ready = vec![false; fates.len()];
    if let Some(block) = block {
        for stub in &built {
            let site = &scan.sites[stub.site];
            let start = block + stub.at;
            let entry = (start + stub.code.entry) as u64;
            let mut code = stub.code.bytes.clone();
            let mut ok = true;
            for &rva in &stub.moved {
                match scan::moved_bytes(image, rva, (start + code.len()) as u64, site.rva, entry) {
                    Some(bytes) => code.extend(bytes),
                    None => ok = false,
                }
            }
            match stubs::jump(
                (start + code.len()) as u64,
                image.base + u64::from(stub.end),
            ) {
                Some(jump) => code.extend(jump),
                None => ok = false,
            }
            if ok {
                unsafe {
                    std::ptr::copy_nonoverlapping(code.as_ptr(), start as *mut u8, code.len());
                }
                ready[stub.site] = true;
            }
        }
        let mut old = 0;
        unsafe {
            VirtualProtect(block as *const _, total, PAGE_EXECUTE_READ, &mut old);
            FlushInstructionCache(GetCurrentProcess(), block as *const _, total);
        }
    }
    let entries: Vec<(usize, u64)> = match block {
        Some(block) => built
            .iter()
            .map(|s| (s.site, (block + s.at + s.code.entry) as u64))
            .collect(),
        None => Vec::new(),
    };
    for (i, (site, fate)) in scan.sites.iter().zip(fates.iter_mut()).enumerate() {
        let Fate::Rewrite(plan) = fate else { continue };
        let end = plan.end(site);
        let Some(old) = image
            .bytes(site.rva, (end - site.rva) as usize)
            .map(<[u8]>::to_vec)
        else {
            *fate = Fate::Left("site bytes unreadable");
            continue;
        };
        let at = image.base + u64::from(site.rva);
        let new = if *plan == Plan::Nop {
            let Some(nop) = stubs::nop(old.len()) else {
                *fate = Fate::Left("no nop of length");
                continue;
            };
            nop.to_vec()
        } else {
            let entry = entries.iter().find(|(s, _)| *s == i).map(|(_, e)| *e);
            let Some(jump) = entry.filter(|_| ready[i]).and_then(|e| stubs::jump(at, e)) else {
                *fate = Fate::Left("stub out of rel32 reach");
                continue;
            };
            let mut new = vec![0xCC; old.len()];
            new[..5].copy_from_slice(&jump);
            new
        };
        if let Err(e) = unsafe { crate::detour::patch(at as usize, &old, &new) } {
            tracing::warn!("console instructions: +{:#x} not rewritten: {e}", site.rva);
            *fate = Fate::Left("site patch failed");
        }
    }
}

unsafe fn trap(image: &Image<'_>, scan: &scan::Scan, fates: &mut [Fate]) {
    let mut list = Vec::new();
    for (site, fate) in scan.sites.iter().zip(fates.iter()) {
        if *fate == Fate::Trap {
            let mut bytes = [0u8; TRAPPED_LEN];
            let have = image.bytes_upto(site.rva, TRAPPED_LEN);
            bytes[..have.len()].copy_from_slice(have);
            list.push(Trapped {
                at: image.base + u64::from(site.rva),
                bytes,
            });
        }
    }
    if list.is_empty() {
        return;
    }
    let windows: Vec<(u64, [u8; 2])> = list
        .iter()
        .map(|t| (t.at, [t.bytes[0], t.bytes[1]]))
        .collect();
    if !publish_traps(list) {
        for fate in fates.iter_mut().filter(|f| **f == Fate::Trap) {
            *fate = Fate::Native;
        }
        return;
    }
    for (site, fate) in scan.sites.iter().zip(fates.iter_mut()) {
        if *fate != Fate::Trap {
            continue;
        }
        let at = image.base + u64::from(site.rva);
        let Some((_, old)) = windows.iter().find(|(a, _)| *a == at) else {
            continue;
        };
        if let Err(e) = unsafe { crate::detour::patch(at as usize, old, &stubs::UD2) } {
            tracing::warn!("console instructions: +{:#x} not trapped: {e}", site.rva);
            *fate = Fate::Native;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_decimal_and_hex_umwait_ticks() {
        assert_eq!(umwait_ticks("1024"), Some(1024));
        assert_eq!(umwait_ticks(" 0x1000 "), Some(4096));
        assert_eq!(umwait_ticks("0Xff"), Some(255));
        assert_eq!(umwait_ticks("nope"), None);
    }

    #[test]
    fn generates_valid_clzero_loop_and_insertq_stubs() {
        let loop_stub = stubs::clzero_loop(2).expect("rdx limit");
        assert!(!loop_stub.bytes.is_empty());
        assert!(stubs::clzero_loop(stubs::RAX).is_none());
        assert!(stubs::clzero_loop(stubs::RSP).is_none());

        let imm_stub = stubs::insertq_immediate(1, 2, 16, 8);
        assert!(imm_stub.entry > 0 && imm_stub.entry < imm_stub.bytes.len());

        let reg_stub = stubs::insertq_register(0, 1);
        assert!(reg_stub.entry > 0 && reg_stub.entry < reg_stub.bytes.len());
    }
}
