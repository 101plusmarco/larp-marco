//! SEH guard around D3D12 PSO compilation and persistent per-driver
//! quarantine of pipelines that fault inside the driver's shader compiler.
//!
//! When a driver's compiler raises a structured exception during
//! `Create*PipelineState`, the C shim (`native/guard.c`) catches it, records
//! the faulting module/address, quarantines the pipeline hash for the current
//! adapter+driver identity in `pipelines-set-aside.txt`, and returns `E_FAIL`
//! so the process continues cleanly without crashing.

mod rules;

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{E_FAIL, E_POINTER};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, Interface};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fault {
    pub(crate) code: u32,
    pub(crate) at: u64,
    pub(crate) access: u64,
    pub(crate) address: u64,
}

unsafe extern "C" {
    fn larp_guarded_create(
        create: *const c_void,
        this: *mut c_void,
        desc: *const c_void,
        riid: *const GUID,
        out: *mut *mut c_void,
        fault: *mut Fault,
        strict: i32,
    ) -> HRESULT;
    #[cfg(test)]
    fn larp_amd_compiler_read(
        code: u32,
        count: u32,
        access: usize,
        address: usize,
        at: *const c_void,
        compiler: *const c_void,
    ) -> i32;
}

unsafe extern "system" {
    fn larp_guard_fault_for_test(
        this: *mut c_void,
        desc: *const c_void,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT;

    #[cfg(test)]
    fn larp_guard_execute_fault_for_test(
        this: *mut c_void,
        desc: *const c_void,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT;
}

thread_local! {
    static FAULT: Cell<Option<(Fault, bool)>> = const { Cell::new(None) };
    static STOPPED: Cell<bool> = const { Cell::new(false) };
}

static SET_ASIDE: AtomicU64 = AtomicU64::new(0);
static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

#[allow(dead_code)]
pub(crate) fn counts() -> (u64, u64) {
    (SET_ASIDE.load(Relaxed), PASSED_OVER.load(Relaxed))
}

/// Guarded `ID3D12Device::CreateComputePipelineState`.
///
/// # Safety
/// `desc` must be a valid compute pipeline state description pointing at live data.
pub(crate) unsafe fn compute(
    device: &ID3D12Device,
    desc: &D3D12_COMPUTE_PIPELINE_STATE_DESC,
) -> windows::core::Result<ID3D12PipelineState> {
    let _held = super::shader_gate::hold();
    let entry = Interface::vtable(device).CreateComputePipelineState as *const c_void;
    unsafe { call(entry, device.as_raw(), std::ptr::from_ref(desc).cast(), true) }
}

/// Guarded `ID3D12Device::CreateGraphicsPipelineState`.
///
/// # Safety
/// `desc` must be a valid graphics pipeline state description pointing at live data.
pub(crate) unsafe fn graphics(
    device: &ID3D12Device,
    desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
) -> windows::core::Result<ID3D12PipelineState> {
    let _held = super::shader_gate::hold();
    let entry = Interface::vtable(device).CreateGraphicsPipelineState as *const c_void;
    unsafe { call(entry, device.as_raw(), std::ptr::from_ref(desc).cast(), true) }
}

/// Guarded `ID3D12Device2::CreatePipelineState`.
///
/// # Safety
/// `desc` must describe a valid pipeline state subobject stream pointing at live data.
pub(crate) unsafe fn stream(
    device: &ID3D12Device2,
    desc: &D3D12_PIPELINE_STATE_STREAM_DESC,
) -> windows::core::Result<ID3D12PipelineState> {
    let _held = super::shader_gate::hold();
    let entry = Interface::vtable(device).CreatePipelineState as *const c_void;
    unsafe { call(entry, device.as_raw(), std::ptr::from_ref(desc).cast(), false) }
}

unsafe fn call(
    create: *const c_void,
    this: *mut c_void,
    desc: *const c_void,
    graphics_or_compute: bool,
) -> windows::core::Result<ID3D12PipelineState> {
    let injected = inject();
    let strict = graphics_or_compute
        && !injected
        && is_amd_card()
        && compiler_worker(std::thread::current().name());
    let create = if injected {
        larp_guard_fault_for_test as *const c_void
    } else {
        create
    };
    let mut fault = Fault::default();
    let mut out = std::ptr::null_mut();
    let result = unsafe {
        larp_guarded_create(
            create,
            this,
            desc,
            &ID3D12PipelineState::IID,
            &mut out,
            &mut fault,
            i32::from(strict),
        )
    };
    if fault.code != 0 {
        FAULT.set(Some((fault, injected)));
        return Err(windows::core::Error::new(
            E_FAIL,
            format!("the driver's compiler faulted: {}", described(&fault)),
        ));
    }
    result.ok()?;
    if out.is_null() {
        return Err(E_POINTER.into());
    }
    Ok(unsafe { ID3D12PipelineState::from_raw(out) })
}

fn described(f: &Fault) -> String {
    rules::fault_words(f.code, &module_offset(f.at), f.access, f.address)
}

fn module_offset(at: u64) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            at as usize as *const u16,
            &mut module,
        )
    } != 0;
    if !found {
        return format!("{at:#x}");
    }
    let mut path = [0u16; 512];
    let n = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&path[..n.min(path.len())]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or("?");
    format!("{file}+{:#x}", at.wrapping_sub(module as usize as u64))
}

#[cfg(not(test))]
const LIST_FILE: &str = "pipelines-set-aside.txt";

fn compiler_worker(name: Option<&str>) -> bool {
    name.and_then(|s| s.rsplit_once('-')).is_some_and(|(pool, index)| {
        matches!(pool, "larp-pipelines" | "precompile" | "precompile-retry")
            && !index.is_empty()
            && index.bytes().all(|c| c.is_ascii_digit())
    })
}

fn list() -> &'static Mutex<rules::List> {
    static LIST: OnceLock<Mutex<rules::List>> = OnceLock::new();
    LIST.get_or_init(|| {
        #[cfg(test)]
        let (driver, path) = ("test".to_owned(), None);
        #[cfg(not(test))]
        let (driver, path) = (
            crate::host::adapter_driver_tag().unwrap_or_else(|| "unknown".to_owned()),
            super::blobs::dir().map(|dir| dir.join(LIST_FILE)),
        );
        let list = rules::List::load(path, &driver, fault_test().is_some());
        if !list.is_empty() {
            tracing::warn!(
                pipelines = list.len(),
                file = ?list.path(),
                driver = list.driver(),
                "compiler guard: pipelines the driver's compiler faulted on, set aside by earlier runs on this card \
                 and driver, are passed over (their draws or dispatches are dropped)"
            );
        }
        Mutex::new(list)
    })
}

pub(crate) fn begin() {
    STOPPED.set(false);
    FAULT.set(None);
}

pub(crate) fn listed(name: &str) -> Option<windows::core::Error> {
    let list = list().lock().unwrap_or_else(|e| e.into_inner());
    if !list.holds(name) {
        return None;
    }
    PASSED_OVER.fetch_add(1, Relaxed);
    STOPPED.set(true);
    static SAID: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
    if SAID
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert(name.to_owned())
    {
        tracing::warn!(
            "pipeline set aside for this driver: {name} (set aside by an earlier run on this card and driver ({}); passed over)",
            list.driver()
        );
    }
    Some(windows::core::Error::new(
        E_FAIL,
        format!(
            "set aside: the driver's compiler faulted on this pipeline on this card and driver ({}; {})",
            list.driver(),
            list.path()
                .map_or_else(|| "this run".to_owned(), |p| p.display().to_string())
        ),
    ))
}

pub(crate) fn faulted(name: &str, kind: &str, shaders: &str) -> Option<windows::core::Error> {
    let (fault, injected) = FAULT.take()?;
    STOPPED.set(true);
    SET_ASIDE.fetch_add(1, Relaxed);
    let said = described(&fault);
    {
        let mut list = list().lock().unwrap_or_else(|e| e.into_inner());
        let entry = rules::Entry {
            name: name.to_owned(),
            driver: list.driver().to_owned(),
            kind: kind.to_owned(),
            code: fault.code,
            time: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            injected,
            shaders: shaders.to_owned(),
        };
        let written = list.add(&entry);
        let cap = card_cap();
        tracing::warn!(
            card = %card_words(),
            driver_version = %card().2.map_or_else(|| "not known".to_owned(), |v| rules::DriverVersion(v).dotted()),
            workers_cap = cap.map_or(0, |c| c.cap),
            workers_cap_reason = cap.map_or("none", |c| c.reason()),
            pipeline = name,
            kind,
            shaders,
            fault = %said,
            injected,
            driver = list.driver(),
            list = %list.path().map_or_else(|| "none (no cache folder: this run only)".to_owned(), |p| p.display().to_string()),
            not_written = ?written.err(),
            "compiler guard: the driver's compiler faulted making a pipeline; the run goes on without it, and future runs on this card and driver will skip it"
        );
    }
    watch();
    Some(windows::core::Error::new(
        E_FAIL,
        format!("the driver's compiler faulted ({said}); set aside"),
    ))
}

pub(crate) fn stopped() -> bool {
    STOPPED.get()
}

fn watch() {
    #[cfg(not(test))]
    {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            let spawned = std::thread::Builder::new()
                .name("larp-compiler-guard".into())
                .spawn(|| loop {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    if let Some((us, what)) = super::blobs::longest_call()
                        && rules::stuck(us / 1000)
                    {
                        crate::host::fail(format_args!(
                            "pipelines: {what} has run for {} s since the driver's compiler faulted (compiler guard): \
                             the driver is taken as stuck where the fault left it; the pipeline that faulted is set \
                             aside, the next run passes over it",
                            us / 1_000_000
                        ));
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "compiler guard: no watcher for a driver stuck after a fault");
            }
        });
    }
}

/// Caps concurrent PSO compiler workers on AMD GPUs whose shader compiler can
/// fault under high thread concurrency. Never caps NVIDIA or Intel GPUs.
pub(crate) fn workers_for_card(wanted: usize) -> usize {
    let cap = card_cap();
    let workers = rules::capped(wanted, cap.map(|c| c.cap));
    if workers < wanted
        && let Some(cap) = cap
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                wanted,
                workers,
                card_vendor = rules::CardCap::VENDOR,
                card_arch = cap.arch.name(),
                driver = %cap.driver.map_or_else(|| "not known".to_owned(), |d| d.dotted()),
                reason = cap.reason(),
                "pipeline workers: capped to {} on AMD ({}) for driver compiler stability \
                 (LARP_COMPILER_WORKERS_AMD=<n> to override, =0 to disable)",
                cap.cap,
                cap.arch.name()
            );
        });
    }
    workers
}

fn is_amd_card() -> bool {
    card().0 == rules::AMD
}

pub(crate) fn card_cap() -> Option<rules::CardCap> {
    static SWITCH: OnceLock<rules::AmdSwitch> = OnceLock::new();
    let switch = *SWITCH.get_or_init(|| {
        rules::amd_switch(std::env::var("LARP_COMPILER_WORKERS_AMD").ok().as_deref())
    });
    let (vendor, device, driver) = card();
    rules::card_cap(vendor, device, driver.map(rules::DriverVersion), switch)
}

fn card() -> (u32, u32, Option<u64>) {
    #[cfg(test)]
    if let Some(vendor) = TEST_VENDOR.get() {
        return (vendor, TEST_DEVICE.get(), None);
    }
    static CARD: OnceLock<(u32, u32, Option<u64>)> = OnceLock::new();
    if let Some(card) = CARD.get() {
        return *card;
    }
    let real = crate::host::adapter_pci_and_driver();
    if real.0 != 0 {
        let _ = CARD.set(real);
    }
    real
}

fn card_words() -> String {
    let (vendor, device, _) = card();
    let maker = match vendor {
        rules::AMD => "AMD",
        0x10DE => "NVIDIA",
        0x8086 => "Intel",
        0 => "none",
        _ => "other",
    };
    let arch = if vendor == rules::AMD {
        format!(" ({})", rules::amd_arch(device).name())
    } else {
        String::new()
    };
    format!("{maker} {device:#06x}{arch}")
}

#[cfg(test)]
thread_local! {
    static TEST_VENDOR: Cell<Option<u32>> = const { Cell::new(None) };
    static TEST_DEVICE: Cell<u32> = const { Cell::new(0) };
}

fn fault_test() -> Option<u64> {
    #[cfg(feature = "diagnostics")]
    {
        static AT: OnceLock<Option<u64>> = OnceLock::new();
        *AT.get_or_init(|| {
            let at = rules::fault_at(std::env::var("LARP_COMPILER_FAULT_TEST").ok().as_deref());
            if let Some(n) = at {
                tracing::warn!(
                    n,
                    "compiler guard: creation {n} on a pipeline worker will inject a test fault (LARP_COMPILER_FAULT_TEST)"
                );
            }
            at
        })
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        None
    }
}

fn inject() -> bool {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let Some(at) = fault_test() else {
        return false;
    };
    let worker = std::thread::current()
        .name()
        .and_then(|n| n.strip_prefix("larp-pipelines-"))
        .is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()));
    worker && SEEN.fetch_add(1, Relaxed) + 1 == at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seh_guard_catches_read_and_execute_access_violations() {
        for func in [
            larp_guard_fault_for_test as *const c_void,
            larp_guard_execute_fault_for_test as *const c_void,
        ] {
            let mut fault = Fault::default();
            let mut out = std::ptr::null_mut();
            let hr = unsafe {
                larp_guarded_create(
                    func,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &ID3D12PipelineState::IID,
                    &mut out,
                    &mut fault,
                    0,
                )
            };
            assert_eq!(hr, E_FAIL);
            assert!(out.is_null());
            assert_eq!(fault.code, 0xC000_0005);
        }
    }

    #[test]
    fn amd_worker_cap_only_applies_to_amd_cards() {
        assert_eq!(rules::card_cap(0x10DE, 0x2684, None, rules::AmdSwitch::Table), None);
        assert_eq!(rules::card_cap(0x8086, 0x56A0, None, rules::AmdSwitch::Table), None);
        let amd = rules::card_cap(rules::AMD, 0x7550, None, rules::AmdSwitch::Table).unwrap();
        assert_eq!(amd.arch, rules::AmdArch::Rdna4);
        assert_eq!(amd.cap, rules::AMD_WORKERS);
        assert_eq!(rules::card_cap(rules::AMD, 0x7550, None, rules::AmdSwitch::Off), None);
        let custom = rules::card_cap(rules::AMD, 0x744C, None, rules::AmdSwitch::Set(4)).unwrap();
        assert_eq!(custom.arch, rules::AmdArch::Rdna3);
        assert_eq!(custom.cap, 4);
    }

    #[test]
    fn quarantine_entry_round_trips_and_filters_by_driver() {
        let entry = rules::Entry {
            name: "0123456789abcdef0123456789abcdef".to_owned(),
            driver: "1002-7550-32.0.1".to_owned(),
            kind: "graphics".to_owned(),
            code: 0xC000_0005,
            time: 1_700_000_000,
            injected: false,
            shaders: "vertex a pixel b".to_owned(),
        };
        let parsed = rules::Entry::parse(&entry.line()).expect("valid line");
        assert_eq!(parsed, entry);
        assert!(parsed.holds("1002-7550-32.0.1", false));
        assert!(!parsed.holds("1002-7550-32.0.2", false));
    }

    #[test]
    fn in_flight_journal_and_settle_confirm_second_crash() {
        let a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
        let b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned();
        let journal = format!("+{a}\n+{b}\n-{b}\n");
        let open = rules::in_flight(&journal);
        assert_eq!(open, vec![a.clone()]);
        let (confirmed1, suspects1) = rules::settle(&open, &std::collections::HashSet::new());
        assert!(confirmed1.is_empty());
        assert!(suspects1.contains(&a));
        let (confirmed2, suspects2) = rules::settle(&open, &suspects1);
        assert_eq!(confirmed2, vec![a.clone()]);
        assert!(!suspects2.contains(&a));
    }

    #[test]
    fn strict_filter_checks_null_page_read_inside_compiler_image() {
        let here = strict_filter_checks_null_page_read_inside_compiler_image as *const c_void;
        let mut module = std::ptr::null_mut();
        let ok = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleExW(
                windows_sys::Win32::System::LibraryLoader::GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | windows_sys::Win32::System::LibraryLoader::GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                here as *const u16,
                &mut module,
            )
        } != 0;
        assert!(ok);
        assert_eq!(unsafe { larp_amd_compiler_read(0xC000_0005, 2, 0, 0x10, here, module as *const c_void) }, 1);
        assert_eq!(unsafe { larp_amd_compiler_read(0xC000_0005, 2, 1, 0x10, here, module as *const c_void) }, 0);
        assert_eq!(unsafe { larp_amd_compiler_read(0xC000_0005, 2, 0, 0x20000, here, module as *const c_void) }, 0);
        assert_eq!(unsafe { larp_amd_compiler_read(0xC000_0005, 2, 0, 0x10, here, std::ptr::null()) }, 0);
    }
}
