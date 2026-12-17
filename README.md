# larp-marco

[![CI](https://github.com/101plusmarco/larp-marco/actions/workflows/ci.yml/badge.svg)](https://github.com/101plusmarco/larp-marco/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/101plusmarco/larp-marco?label=latest%20release)](https://github.com/101plusmarco/larp-marco/releases/latest)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

**larp-marco** is an independent, performance- and stability-focused fork of [LarpCity](https://github.com/larpcity/larp) (itself derived from [VIctory](https://github.com/Marvisak/VIctory) and CNF's original `larp`), a compatibility layer that runs an Xbox Series title natively on Windows from files the user supplies.

A release build of **larp-marco** identifies itself as `LarpCity v1.4.0-marco` in the window title bar and logs `larp build v1.4.0-marco` on startup (local builds without `LARP_BUILD` show `dev`). All runtime filenames and switches remain compatible with existing Larp folders (`larp.exe`, `options.ini`, `controls.ini`, `game-dir.txt`, `data\`, `cache\`, and `LARP_*` environment variables).

**This repository contains no game files, code, or assets.** You must provide your own copy of the game. This project is not affiliated with or endorsed by the game's developer or publisher.

---

## What's Different in `larp-marco` (v1.4.0)

### New in `v1.4.0` — Runtime, Shader, GPU, Loader & HLE Overhaul
- **Build profile, allocator & formats:** Targets `x86-64-v3` on Windows MSVC with fat LTO and single-CGU release codegen; adds RAM/Job-Object-aware `AdaptiveHeap` (tuned mimalloc on `>24 GiB`, system heap on `<=24 GiB`, `LARP_ALLOCATOR` / `LARP_MIMALLOC_TUNE`); accelerates BCPack decoding (`even_bits`, branchless `spread8`, aligned references, `anchor_mask`); adds lock-free per-present CSV frame telemetry (`LARP_FRAME_FILE`).
- **Loader, CPU rewrite & HLE:** Static x86 console instruction rewriting (`clzero`/loops → SSE `movdqa`, `insertq`, `monitorx`/`mwaitx` → Intel `UMWAIT` or TEB polling); signature-verified `int3` deadlock recovery; MMCSS `"Pro Audio"` & FFT reverb offload pool; automatic 50 µs wait spin on `>=12` CPUs; tick-synchronized input polling; async background save writer; `MEM_RESERVE_PLACEHOLDER` low-4 GiB memory cushion; display keep-awake and process priority management.
- **Task graph, scheduler & runtime guards:** Stranded-worker join wakeup; dynamic weighted LPT subrender phase scheduler; bounded SwissTable probe and free-list walk guards; RT specular reflection resolve/lattice fix and teardown guard; expanded FPS caps (`20`/`30`/`40`/`60`/`120`/`unlocked`, including `LARP_FRAME_RATE=unlocked`).
- **GPU stability, visual accuracy & frame pacing:** C-level SEH driver compiler crash guard with persistent per-driver quarantine and AMD worker cap; 256-striped per-shader PSO compile/drop serialization (`LARP_SHADER_GATE`); automatic replacement-shader refusal fallback (`LARP_SHADER_REPLACE_RETRY`) and >32 KiB unread mesh-output pruning (`LARP_MESH_OUTPUT_PRUNE`); Reflex pre-tick sleep circuit breaker (`LARP_TICK_SLEEP_GUARD`); hybrid coarse-sleep + spin-wait frame pacing (`LARP_FRAME_SPIN_MARGIN`); forced anisotropic filtering (`LARP_ANISOTROPY`) with live sampler remaking; off-submit command allocator reset thread (`LARP_RETIRE_OFF_SUBMIT`); lock-free 128-slot readback ring (`LARP_READBACK_RING`); `LAYOUT_UNDEFINED` texture content preservation with submit-time prelude reconciliation (`LARP_KEEP_CONTENTS`); 3D volume texture mip slice-group addressing (`LARP_VOLUME_MIPS`); `PREFER_FAST_TRACE` TLAS & auto `MINIMIZE_MEMORY` BLAS on `< 9 GiB` VRAM GPUs; cross-queue RTAS hazard tracking; comment-insensitive shader cache digest with AMD profile keying.
- **Shader translator & HLSL replacements (`Cache: FULL`):** Adds `CS_CloudDensityField` (`0908c3a85098c08c`, with hoisted descriptor lookups), `CS_ProjectionIteration` (`a25ed0e3d4d521ba`), and `CS_VirtualTable_SortJobs` (`b1317a69b11072be`, with unrolled scan & branchless block prefix sum); upgrades `eae3498e6553afa8` with early group exit and wave-width-independent aggregation; re-rolls depth-march loops in `191ecaed66eea3b1`; enforces `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES` at build time; adds 3-op subnormal f32→f16 fallback, TGSM negated-add `cmpxchg` rewrite, DXIL single-interpolation-mode-per-row normalization, small-diamond if-conversion & speculable block chaining with phi-agreement checks, uniform PS heap index hoisting, AMD-gated shader profile, miss ray-ID guard, and `s_cbranch_execz` scalar hoisting.

### Upstream `v1.4-rc.1` Stability, GPU, Shader & Input Fixes (Tailored for `larp-marco`)
- **Memory, pager & GPU sync stability:** Eliminated lock-held heap/slab creation and mip allocation stalls; moved descriptor/resource retirement out of hot locks; added checked page-range math, pending-block byte budgets, and lightweight TLS refusal-streak backoff in the pager; added `buffer_held` residency tracking, epoch-reserved texture events, TLS frame snapshots, `run_own` graphics fence synchronization, and unified GPU reaper byte/entry budgets.
- **DLSS, D3D12 spec & crash recovery:** Shared render-size clamping and 256-tile lighting bounds (`larp_core::upscale`), Ampere/Turing Preset K default, `host_if_initialized` guards, zero-SRV/CBV & VB/IB bounds clamping, `D3D12MemAlloc` TLSF initialization fix, command-list copy/clear/resolve/indirect guards, sampler sanitization with `D3D12_OPTIONS19`, `GetCopyableFootprints` sizing, 1-bit CLOCK descriptor eviction, and pipeline compile panic recovery with RAII cleanup.
- **Driving stutter, cache & RT reuse:** 64-byte aligned `ListDrawCounts`, headroom-tiered `LARP_KEEP_WORLD_LOAD` (default-on), `RUNTIME_ONLY` manifest filtering, AVX2 `MOVNTDQA` streaming mip reads, batched 16 MiB idle shadow releases, deduplicated RT `live_parts`, and precomputed `geom_sig` RT update index reuse skipping redundant compacted-size queries.
- **Shader translator & HLSL replacements (`Cache: FULL`):** Fixed tabled raw-view shifts (`t253`), switched shadow tile counters/writers to `RWBuffer<uint>` (plus `eae3498e6553afa8` replacement), reused pre-branch ballot in GI binning, clamped negative ray-query `TMin` across 7 RT replacements while preserving `v1.2.0` shader wins, fixed `execz` reconvergence barriers, uniform vs non-uniform heap handle folding/reuse, composite `SLOT_STRIDES` phi resolution, cube explicit-gradient `_cl` LOD clamping, `v_permlane` console-lane detection, exact `v_cvt_rpi_i32_f32` / `s_add_i32` overflow, bit-exact subnormal ray extents, and idle LDS read guards.
- **PE, loader, HLE & input:** Bounded PE/relocation parsing and TLS callback counts, stderr-tolerant crash logging, hardened system DLL loading and `GetModuleFileName` handling, cross-mode `SetThreadAffinityMask`, DirectStorage worker panic containment, XAsync task reclaim & zeroed `AsyncBlock` reuse (preserving `TimerWheel`), coherent packed `AtomicU64` raw mouse motion, automatic mouse recapture after map/F10/focus loss without a mouse move, pad-opened map cursor suppression, controller-disconnected stand-in hold (`DropPause`), and keeping `Space=X` jump on boats.

### Graphics Settings ~5 FPS Drop Fix
- Fixed persistent severe FPS drops (~5 FPS until restarting the game) when changing graphics settings mid-session.
- Reclaims VRAM synchronously on frame resets and alias-pool replacements, fixes ray-tracing `LIVE` and `HEAP_SLOTS` leaks, enforces create-before-destroy ordering in DLSS / DLSS-FG / hudless / sharpen paths, prevents Streamline from retaining DLSS-FG resources when disabled, and adds `ResizeBuffers` backoff.

### GPU Compute, Barriers & Ray-Tracing Performance
- **Eliminated global GPU stalls:** Replaces remaining global NULL UAV barriers across card hashing/fetching, readbacks, RT job sizing, and MVFG with exact resource-scoped UAV barriers; batches legacy texture transitions, mip uploads, MVFG history copies, and DLSS-FG transitions.
- **Vectorized internal compute shaders (`/O3` on native Windows):** Upgrades `CARD_COMPARE_WIDE`, `CARD_FETCH`, and RT `COPY` to `uint4` structured buffers with parallel tree reduction; vectorizes RT `INSTANCES`/`DECODE`/`TRIANGLES` reads; gates diagnostic indirect-meshlet atomics out of release builds; hoists MVFG PSO/root-table binds out of loops.
- **Ray-tracing hot path:** Caches `DEFAULT`-heap VRAM descriptor tables (`VramTable`), shares COW `Arc<Range>` backing during static BLAS compaction, and uses direct `list7` calls.
- **F9 overlay & root signature:** Tracks back-buffer state across overlay rendering to avoid 4-barrier ping-pong when F9 is shown; marks `SLOT_TABLES` (`t252`) `DATA_STATIC_WHILE_SET_AT_EXECUTE`.

### HLSL Replacement Compute Shaders (`bin\shader-replace\`, `Cache: FULL`)
- **Zero-barrier Wave32 GI shader binning:** Replaces the 10-barrier-per-iteration histogram waterfall loop across 4 `ScreenProbes_TraceRays_BVH_*_ShaderBinning*` shaders with `WaveReadLaneFirst` + `WaveActiveCountBits` coalescing and removes 4 KiB dead `groupshared` arrays.
- **Transmission volumetrics early-out:** Skips loading 53 descriptors and running the 1,500-line `setup()` on completely dry 8×8 tiles (and dry lanes) across all 3 `CS_TransmissionVolumetrics*` shaders; eliminates duplicate `GatherRed` fetches.
- **Shadow ray tracing (`trace_shadow_rays.hlsli`):** Caches buffer handles and `view_shifts` across all 5 `CS_TraceShadowRays_*` passes (removing 53 of 57 redundant shift loads), deduplicates record/UV-scale loads, and widens contiguous reads to `Load2`/`Load3`/`Load4`.
- **TGSM & compute pass cleanup:** Deletes 12 dead write-only 2 KiB `groupshared` arrays and shrinks 4 tail-only arrays (`-13.8 KiB` TGSM) for better SM occupancy; switches `CS_SortRayTiles` prefix sums to `WavePrefixSum`; moves `CS_Gather_Classified_4` uniform LUT setup to a single lane; replaces a 165-line diamond switch in `CS_ShadowRenderTiledCascades` with a 32-entry LUT.

### CPU Frame Recording, Sync & Streaming
- **Lower lock contention:** Adds a lock-free reader fast path to title-memory span tracking (`watch`), moves descriptor and title view tables to `RwLock` with clone-free `view_alive` checks, and adds lock-free buffer-slot and format-support fast paths.
- **Leaner command recording:** Removes COM `GetGPUVirtualAddress()` hot-path overhead, deduplicates identical `set_targets` binds, caches TLS RTV/DSV handles, gates idle `CardClock` telemetry, and skips zero-duration late frame sleeps.
- **Parallel texture detiling:** Upgrades texture detiling from a single thread to a bounded 2–4 worker pool.

### Runtime GPU Shader Codegen (`Cache: FULL`)
- **Loop-Invariant Code Motion (LICM):** Hoists loop-invariant pure ALU ops and bounded host-table (`SLOT_TABLES`, `SLOT_SHIFTS`, `SLOT_MEMORY`, `SLOT_STRIDES`) handle chains out of natural loops.
- **DXIL constant folding, alignment & store coalescing:** Folds integer constant chains and power-of-two multiplies to shifts, propagates 8/16-byte alignment to provably 16-byte-aligned raw buffer loads/stores, and coalesces adjacent scalar raw stores into vectorized masks (`3`/`7`/`15`).
- **Hardware f16 & NVIDIA wave32 specialization:** Emits 1-op `dx.op.legacyF32ToF16` when provably in f16 range, eliminates dead upper-32-lane work in `first_lane()` on wave32, and keeps uniform handles in `size_view_handle()` on NVIDIA (preserving the AMD workaround behind `!host_nvidia()`).

### Codebase Cleanup & Reliability
- Unified environment boolean switches onto `larp_core::switch`, replaced manual TLS cleanup with RAII guards, removed dead code, deduplicated mip maps, and eliminated parallel unit-test flakiness.

---

## Quick Start (Windows NVIDIA)

Download from [**Releases**](https://github.com/101plusmarco/larp-marco/releases/latest):

- **First-time install (`FULL` zip, ~130 MB):** `larp-marco-v1.4.0-windows-nvidia-FULL.zip` — complete ready-to-run folder including `bin\larp.exe`, `bin\shader-replace\`, DLSS, FSR, Agility SDK (`D3D12\`), VC++ runtime DLLs, and launcher scripts.
- **Updating an existing Larp / larp-marco folder (`UPDATE` zip, ~18 MB):** `larp-marco-v1.4.0-windows-nvidia-UPDATE.zip` — replaces `bin\larp.exe`, `bin\shader-replace\`, and launcher scripts while preserving `options.ini`, `controls.ini`, `game-dir.txt`, `user.ps1`/`user.env`, `data\` (saves), `cache\`, and mods.

### First Install Steps
1. **Extract** `larp-marco-v1.4.0-windows-nvidia-FULL.zip` into a new folder (not inside your game folder).
2. **Run `configure.cmd`** once and select your unpacked game folder (containing `game_scarlett_master.exe` and `.rpf` files).
3. **NVIDIA shader heap (once):** Open **PowerShell as Administrator** in the extracted folder and run:
   ```powershell
   .\bin\larp.exe nv-profile --mb 2048
   ```
   Use `--mb 1024` on 8–10 GB VRAM GPUs.
4. **Laptops / hybrid GPUs:** In **Windows Settings → System → Display → Graphics**, add `bin\larp.exe` and set it to **High Performance** (dedicated GPU).
5. **Launch** with `series-s.cmd` (recommended for 8–12 GB VRAM) or `series-x.cmd` (16 GB+ VRAM). Wait for the shader compilation counter at the top of the window to reach 100% before pressing input.

> **Shader Cache Note (`v1.4.0`):** Because `v1.4.0` updates runtime DXIL codegen and replacement shaders (`Cache: FULL`), the first launch rebuilds translated shaders once automatically while reusing driver PSO blobs for unchanged DXIL. **Do not delete `data\` (your saves).**

### In-Game Hotkeys

| Key | Action |
|---|---|
| `F9` | Toggle performance overlay |
| `F10` | Open in-game Settings, Language & Controls menu |
| `F7` | Toggle First-Person camera view |
| `Backspace` | Open MFG Unlocker menu (when `LARP_MFG_UNLOCKER=1`) |

---

## Documentation

| Guide | What It Covers |
|---|---|
| **[Setup, Quick Start & Save Migration](docs/setup-and-quickstart.md)** | Folder layout, `nv-profile`, VRAM presets (`series-s` vs `series-x`), save transfers, MFG Unlocker + Streamline |
| **[Troubleshooting & Crash Reference](docs/troubleshooting-and-crashes.md)** | Common exit codes, GPU device removal (`0x887A0005`/`0x887A0006`), VRAM limits |
| **[Controls, KBM, DualSense & Mods](docs/controls-and-input.md)** | Raw Input mouse look, `controls.example.ini`, DualSense HID, `mods\` loader |
| **[Frame Generation](docs/frame-generation.md)** | DLSS-FG, Streamline, FSR FG, MVFG, and MFG Unlocker setup |
| **[CLI & Environment Variables](docs/environment-variables.md)** | Full `larp.exe` CLI and `LARP_*` switch reference |
| **[FAQ](docs/faq.md)** | Common questions, VRAM/RAM behavior, building from source |

---

## Reporting Issues

Before opening an issue on **[larp-marco Issues](https://github.com/101plusmarco/larp-marco/issues)**, generate a sanitized log archive from your Larp folder:

```powershell
.\bin\larp.exe zip-logs
```

Review the archive for any personal paths or settings, then attach `logs\larp-logs-*.zip` along with your **larp-marco version/commit**, **GPU + driver version**, **CPU / RAM**, **launcher (`series-s` / `series-x`)**, and whether you started from a **fresh or existing shader cache**.

---

## Building from Source

Requirements: Windows 10/11 x64, Rust (`stable`), Visual Studio C++ Build Tools (MSVC), and Windows 10/11 SDK (`dxc.exe`).

```powershell
$env:LARP_BUILD = 'v1.4.0-marco'
cargo test --workspace
cargo build --release -p larp
```

This produces `target\release\larp.exe` and compiles replacement shaders into `target\shader-replace\`. Copy `target\release\larp.exe` into an existing release folder's `bin\` directory (which provides the redistributable `D3D12\`, `dlss\`, `fsr\`, and VC++ runtime DLLs), or supply those folders beside `target\release\larp.exe` via `LARP_DLSS_PATH` / `LARP_FSR_PATH`.

---

## Credits & License

`larp-marco` builds directly on the work of upstream projects and contributors:

- **[LarpCity (`larpcity/larp`)](https://github.com/larpcity/larp)** (`GPL-3.0-or-later`) — upstream base and community contributors.
- **CNF (`larp` `1c2a608`)** (`GPL-3.0-or-later`) — original `larp` codebase.
- **[VIctory](https://github.com/Marvisak/VIctory)** (`GPL-3.0-or-later`) — Marvisak and contributors.
- **[Darner](https://github.com/tyr0nsur/Darner)** (`GPL-3.0-or-later`) — DualSense HID, prompts, `nv-profile`, HDR10, audio, and input work.
- **[XCL](https://github.com/ivall/xcl)** (`GPL-2.0-only`) — behavioral reference.

Licensed under **GPL-3.0-or-later**. See [LICENSE](LICENSE).
