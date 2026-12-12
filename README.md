# larp-marco

[![CI](https://github.com/101plusmarco/larp-marco/actions/workflows/ci.yml/badge.svg)](https://github.com/101plusmarco/larp-marco/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/101plusmarco/larp-marco?label=latest%20release)](https://github.com/101plusmarco/larp-marco/releases/latest)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

**larp-marco** is an independent, performance- and stability-focused fork of [LarpCity](https://github.com/larpcity/larp) (itself derived from [VIctory](https://github.com/Marvisak/VIctory) and CNF's original `larp`), a compatibility layer that runs an Xbox Series title natively on Windows from files the user supplies.

A release build of **larp-marco** identifies itself as `LarpCity v1.1.0-marco` in the window title bar and logs `larp build v1.1.0-marco` on startup (local builds without `LARP_BUILD` show `dev`). All runtime filenames and switches remain compatible with existing Larp folders (`larp.exe`, `options.ini`, `controls.ini`, `game-dir.txt`, `data\`, `cache\`, and `LARP_*` environment variables).

**This repository contains no game files, code, or assets.** You must provide your own copy of the game. This project is not affiliated with or endorsed by the game's developer or publisher.

---

## What's Different in `larp-marco` (v1.1.0)

### Graphics Settings ~5 FPS Drop Fix
- Fixed persistent severe FPS drops (~5 FPS until restarting the game) when changing graphics settings mid-session.
- Reclaims VRAM synchronously on frame resets and alias-pool replacements, fixes ray-tracing `LIVE` and `HEAP_SLOTS` leaks, enforces create-before-destroy ordering in DLSS / DLSS-FG / hudless / sharpen paths, prevents Streamline from retaining DLSS-FG resources when disabled, and adds `ResizeBuffers` backoff.

### GPU & Ray-Tracing Performance
- **Tight, batched GPU barriers:** Batches legacy texture `ResourceBarrier` transitions with tight sync/access masks instead of one-by-one `SYNC_ALL`/`ACCESS_COMMON` stalls; removes redundant copy barriers.
- **Scoped UAV & mip batching:** Replaces global NULL UAV barriers in card constant updates and RT build batches with resource-scoped UAV barriers; wave-batches independent mip upload/copy barriers.
- **Ray-tracing hot path:** Caches `DEFAULT`-heap VRAM descriptor tables (`VramTable`), shares COW `Arc<Range>` backing during static BLAS compaction, coalesces `TRIANGLES` vertex loads (`Load2`), and uses direct `list7` calls.
- **F9 overlay & root signature:** Tracks back-buffer state across overlay rendering to avoid 4-barrier ping-pong when F9 is shown; marks `SLOT_TABLES` (`t252`) `DATA_STATIC_WHILE_SET_AT_EXECUTE`.

### CPU Frame Recording, Sync & Streaming
- **Lower lock contention:** Adds a lock-free reader fast path to title-memory span tracking (`watch`), moves descriptor and title view tables to `RwLock` with clone-free `view_alive` checks, and adds lock-free buffer-slot and format-support fast paths.
- **Leaner command recording:** Removes COM `GetGPUVirtualAddress()` hot-path overhead, deduplicates identical `set_targets` binds, caches TLS RTV/DSV handles, gates idle `CardClock` telemetry, and skips zero-duration late frame sleeps.
- **Parallel texture detiling:** Upgrades texture detiling from a single thread to a bounded 2–4 worker pool.

### Runtime GPU Shader Codegen (`Cache: FULL`)
- **Loop-Invariant Code Motion (LICM):** Hoists loop-invariant pure ALU ops and bounded host-table (`SLOT_TABLES`, `SLOT_SHIFTS`, `SLOT_MEMORY`, `SLOT_STRIDES`) handle chains out of natural loops.
- **Hardware f16 conversion fast path:** Emits 1-op `dx.op.legacyF32ToF16` when values are provably in f16 range instead of software emulation.
- **NVIDIA wave32 specialization:** Eliminates dead upper-32-lane work in `first_lane()` on wave32 and keeps uniform handles in `size_view_handle()` on NVIDIA (preserving the AMD workaround behind `!host_nvidia()`).

### Codebase Cleanup & Reliability
- Unified environment boolean switches onto `larp_core::switch`, replaced manual TLS cleanup with RAII guards, removed dead code, deduplicated mip maps, and eliminated parallel unit-test flakiness.

---

## Quick Start (Windows NVIDIA)

Download from [**Releases**](https://github.com/101plusmarco/larp-marco/releases/latest):

- **First-time install (`FULL` zip, ~130 MB):** `larp-marco-v1.1.0-windows-nvidia-FULL.zip` — complete ready-to-run folder including `bin\larp.exe`, `bin\shader-replace\`, DLSS, FSR, Agility SDK (`D3D12\`), VC++ runtime DLLs, and launcher scripts.
- **Updating an existing Larp / larp-marco folder (`UPDATE` zip, ~17 MB):** `larp-marco-v1.1.0-windows-nvidia-UPDATE.zip` — replaces `bin\larp.exe`, `bin\shader-replace\`, and launcher scripts while preserving `options.ini`, `controls.ini`, `game-dir.txt`, `user.ps1`/`user.env`, `data\` (saves), `cache\`, and mods.

### First Install Steps
1. **Extract** `larp-marco-v1.1.0-windows-nvidia-FULL.zip` into a new folder (not inside your game folder).
2. **Run `configure.cmd`** once and select your unpacked game folder (containing `game_scarlett_master.exe` and `.rpf` files).
3. **NVIDIA shader heap (once):** Open **PowerShell as Administrator** in the extracted folder and run:
   ```powershell
   .\bin\larp.exe nv-profile --mb 2048
   ```
   Use `--mb 1024` on 8–10 GB VRAM GPUs.
4. **Laptops / hybrid GPUs:** In **Windows Settings → System → Display → Graphics**, add `bin\larp.exe` and set it to **High Performance** (dedicated GPU).
5. **Launch** with `series-s.cmd` (recommended for 8–12 GB VRAM) or `series-x.cmd` (16 GB+ VRAM). Wait for the shader compilation counter at the top of the window to reach 100% before pressing input.

> **Shader Cache Note (`v1.1.0`):** Because `v1.1.0` updates runtime DXIL codegen (`Cache: FULL`), the first launch rebuilds translated shaders once automatically while reusing driver PSO blobs for unchanged DXIL. **Do not delete `data\` (your saves).**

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
$env:LARP_BUILD = 'v1.1.0-marco'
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
