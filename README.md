# RibbonMux — Video Converter

A native Rust desktop application built with [Rune](https://github.com/anomalyco/rune) (`rune` + `rune-kit`) that analyzes video libraries, batch-converts media to **H.264**, **HEVC**, or **AV1** via **HandBrakeCLI (CPU)**, **FFmpeg (CPU)**, **AMD/Intel GPU (VAAPI)**, or **NVIDIA GPU (NVENC)**, verifies every output (including multi-audio & multi-subtitle stream counts and deep decode checks) before touching or deleting originals, and generates before-vs-after storage savings reports.

Licensed under the [MIT License](LICENSE).

---

## Features

- **Selectable Encoder Backends (`HandBrake (CPU)` | `FFmpeg (CPU)` | `AMD/Intel (VAAPI)` | `NVIDIA (NVENC)`):**
  - **HandBrakeCLI (CPU):** Archival quality `x264` / `x265_10bit` / `svt_av1_10bit` with automatic audio copy fallback, soft subtitles, comb-detect/decomb, and HDR dynamic metadata.
  - **FFmpeg (CPU):** Native host `libx264` / `libx265` / `libsvtav1` without Flatpak sandboxing, streaming live `%`, FPS, and ETA via `-progress pipe:1`.
  - **AMD / Intel GPU (VAAPI):** Hardware-accelerated `h264_vaapi` (8-bit `nv12`), `hevc_vaapi` (8-bit & 10-bit `p010` Main10 + B-frames), and `av1_vaapi` (8-bit & 10-bit `p010`) on `/dev/dri/renderD128` (auto-detects your GPU via `vainfo`, e.g., AMD Radeon RX 9070 XT). Automatically adapts quality controls (`QP` 16–38 for H.264/HEVC; `global_quality` 60–200 for AV1).
  - **NVIDIA GPU (NVENC):** Hardware-accelerated `h264_nvenc` (8-bit), `hevc_nvenc` (8-bit & 10-bit `p010le` Main10), and `av1_nvenc` (8-bit & 10-bit `p010le` on RTX 40/50 series) using VBR constant quality (`-rc vbr -cq <N> -b:v 0`), `-tune hq`, `-spatial-aq 1`, `p1`–`p7` presets (with quarter-res multipass on `p6`/`p7`), and automatic GPU detection via `nvidia-smi`.

- **HandBrake-Style Encoding Options & 1-Click Quality Profiles:**
  - **1-Click Quality Profile Cards:**
    - **Archival / Master:** CRF/RF `19` (18–20 range), `Slow`, `10-bit`, `MKV`, lossless audio/subtitle copy, HDR metadata preserved.
    - **General / Personal Library *(default)*:** CRF/RF `22` (22–24 range), `Slow`, `10-bit`, `MKV`, lossless audio/subtitle copy, HDR metadata preserved.
    - **Streaming / Mobile:** CRF/RF `27` (26–28 range), `Medium`, `8-bit Main` profile, `MP4 Faststart`, `AAC 128k` (or `WebM` + `Opus 128k` for VP9) for maximum device compatibility.
  - **5 Video Codecs:** **H.264** (`x264` / `h264_vaapi` / `h264_nvenc`), **HEVC** (`x265_10bit` / `hevc_vaapi` / `hevc_nvenc`), **AV1** (`svt_av1_10bit` / `av1_vaapi` / `av1_nvenc`), **VP9** (`VP9` / `libvpx-vp9` / `vp9_vaapi`), and **Apple ProRes** (`ff_prores` / `prores_ks` with `Proxy / LT / Standard / HQ / 4444` profiles for DaVinci Resolve editing).
  - **Organized HandBrake-Style Sub-Tabs:**
    - **Video & Codec:** Backend, 5-codec selector, Bit Depth (`8-bit` / `10-bit`), Container (`MKV` / `MP4 Faststart` / `WebM`), Fine Quality Slider + 6-level Speed Presets, Codec Tunes & Profiles, and AV1 Film Grain Synthesis (`-x film-grain`).
    - **Dimensions & Filters:** Never-upscaling Max Resolution cap (`Source` / `4K` / `1080p` / `720p` / `480p`), Peak Framerate cap (`Same as Source` / `60` / `30` / `24 fps`), Auto-Crop, Comb Detect & Decomb, and HDR Dynamic Metadata toggle.
    - **Audio, Subtitles & CLI:** Audio (`Copy All` / `AAC 192k` / `AAC 128k` / `Opus 128k`), Subtitles (`Copy All (Soft)` / `Drop Subtitles`), Extra `--encopts`, and Live CLI Preview with one-click copy.
- **Directory & SMB Analysis:** Point at any local folder, drag-and-drop a directory onto the window, or enter a mounted `smb://` share URL (resolved automatically via GVFS or `/proc/mounts` CIFS mounts).
- **Smart Pre-Scan (`ffprobe`):** Inspects video codec, resolution, duration, audio/subtitle stream counts, and file size. Automatically skips files already at or above the selected target codec (unless **Include Already `<Codec>`** is enabled) as well as hidden/recycle/backup files.
- **Expandable Recursive Queue Tree:** Recursively scans nested folders and presents them as a collapsible/expandable folder tree with per-folder recursive counts/sizes, tri-state folder checkboxes (toggle an entire show or season at once), and **Expand All / Collapse All** controls.
- **Fast In-Place Conversion for Local Mounts (`Auto` | `In-Place` | `Cache`):**
  - `Auto` *(default)* inspects `/proc/mounts` and automatically encodes **in-place** (reading directly from the source into a hidden `.hevc_tmp_*` sibling and atomically renaming after verification—zero staging copy!) on local filesystems (`btrfs`, `ext4`, `xfs`, `zfs`, etc.), while staging safely in `~/.cache/ribbonmux/` for network shares (`cifs`, `nfs`, `gvfs`, `sshfs`).
  - Switch to **`In-Place`** manually anytime to skip staging copies even on fast local SMB/CIFS mounts.
- **HandBrakeCLI Pipeline:**
  - Auto-detects `HandBrakeCLI` from `PATH`, Flatpak (`fr.handbrake.ghb`), or `distrobox-host-exec`.
  - Stages every file locally under `~/.cache/ribbonmux/` before encoding so SMB/NAS shares stay fast and resilient.
  - Preserves all audio tracks (lossless/passthrough copy with AAC fallback), all subtitle tracks (never burned in), chapters, and HDR dynamic metadata inside an MKV container.
  - Streams live progress (`%`, FPS, ETA) for both the active file and the overall batch, with a clean **Stop** button that terminates HandBrake without modifying the source file.
- **Keep or Delete Originals Safely:**
  - **Keep Old (default):** Places the verified `.mkv` output and preserves the original (renaming same-name `.mkv` originals to `<name>.mkv.hevc_bak`, or leaving `.mp4`/`.avi`/etc. originals untouched alongside the new `.mkv`).
  - **Delete Verified:** Requires an explicit confirmation dialog before starting and only deletes an original after **every** verification check and copy-back byte-size check succeeds.
- **Live Bottom Telemetry Bar & System Stats Page:**
  - Always-visible bottom status bar displaying live 1s-sampled **CPU %**, **GPU %**, VRAM, GPU temperature & power draw, and system RAM.
  - Dedicated **System Stats** page (opened from the bottom bar) with live CPU & GPU utilization bars, 60-second history bar charts, VRAM/RAM breakdowns, and active hardware target summary (reads Linux `/proc/stat`, `/proc/meminfo`, AMD/Intel DRM sysfs `gpu_busy_percent` + `hwmon`, and NVIDIA `nvidia-smi`).
- **Before → After Savings Report:**
  - KPI summary cards (**Before**, **After**, **Space Saved**, **Progress**).
  - Visual Blue (new HEVC footprint) vs. Green (reclaimed storage) comparison bars for both the full batch and each individual file.
  - Persistent lifetime conversion history saved at `~/.local/state/ribbonmux/history.json`.
  - One-click **Copy Report**, **Export MD...**, and **Export CSV...**.

---

## Prerequisites

### Runtime Dependencies
- **HandBrakeCLI** — either installed directly in `PATH`, or via the HandBrake Flatpak (`fr.handbrake.ghb`), which bundles `HandBrakeCLI`.
- **`ffprobe`** and **`ffmpeg`** — required for directory analysis and post-encode verification (`Deep Decode` mode uses `ffmpeg`).

### Build Dependencies (building from source)
- **Rust `1.99.1`** (pinned in `rust-toolchain.toml`, required by `anomalyco/rune`).
- Standard Linux desktop graphics/windowing development libraries (Wayland/X11, Vulkan/wgpu, `pkg-config`).

---

## Quick Start

### Download Prebuilt AppImage (Linux x86_64)

Grab the latest `RibbonMux-vX.Y.Z-x86_64.AppImage` from [GitHub Releases](https://github.com/Reiuiji/ribbonmux/releases):

```bash
chmod +x RibbonMux-v*-x86_64.AppImage
./RibbonMux-v*-x86_64.AppImage
```

### Clone, Test & Build from Source

```bash
git clone https://github.com/Reiuiji/ribbonmux.git
cd ribbonmux

# Run all unit tests, headless Rune UI tests, and live encoder end-to-end tests
cargo test

# Build optimized release binary
cargo build --release

# Build a Linux x86_64 AppImage locally (outputs dist/RibbonMux-v<ver>-x86_64.AppImage)
./packaging/build-appimage.sh

# Run directly
./target/release/ribbonmux

# Optional: symlink onto PATH
ln -sf "$(pwd)/target/release/ribbonmux" "$HOME/.local/bin/ribbonmux"
```

### Automated Releases & Auto-Tagging (GitHub Actions)

- **CI (`.github/workflows/ci.yml`):** Runs `cargo test` and `cargo build --release` on every push and pull request to `main`.
- **Auto-Tag & AppImage Release (`.github/workflows/release.yml`):**
  - On push to `main`, automatically computes and pushes the next SemVer tag (`v0.1.0` for the initial release, then `BREAKING CHANGE` / `!:` → **major**, `feat:` → **minor**, other commits → **patch**; include `[skip release]` in a commit message to skip tagging).
  - Builds and verifies `RibbonMux-<tag>-x86_64.AppImage`, a standalone `ribbonmux-<tag>-x86_64-linux.tar.gz`, and `.sha256` checksums, then publishes a GitHub Release with auto-generated release notes.
  - Also supports manual `workflow_dispatch` bumps (`auto` / `patch` / `minor` / `major` / `custom_tag`) or pushing any manual `v*.*.*` tag.

> **Distrobox / Atomic Linux note:** If your Rust `1.99.1` toolchain and Cargo cache live inside a distrobox container (e.g., Arch on Fedora Atomic / Bazzite), build inside your container:
> ```bash
> distrobox enter <your-distrobox> -- sh -c '
>   cargo test && cargo build --release
> '
> ```
> The resulting release binary links cleanly against host libraries and runs directly on the host.

---

## Usage Guide

1. **Choose a Directory:**
   - Click **Browse...** to open the native folder picker (automatically starts analysis), type a local path or `smb://...` URL and click **Analyze**, or drag-and-drop a folder onto the window.
2. **Configure Sidebar Options:**
   - **Encoding Medium:** Choose **H.264** (`x264`), **HEVC** (`x265_10bit`, default), or **AV1** (`svt_av1_10bit`). Changing the target codec updates the RF options, preset labels, and file skip rules automatically.
   - **Original File Handling:**
     - `Keep Old` — Safe default; keeps the original file intact (`.hevc_bak` for same-name `.mkv` sources).
     - `Delete Verified` — Deletes the original only after full verification and copy-back validation succeed. Triggers a confirmation modal before starting.
   - **Post-Encode Verification:**
     - `ffprobe` — Validates container readability, expected target codec stream (`h264`/`hevc`/`av1`), non-zero dimensions, duration match, and audio track preservation.
     - `Deep Decode` *(recommended default)* — Runs all `ffprobe` checks **plus** an `ffmpeg -v error -xerror -f null -` bitstream decode check (full decode for clips ≤ 3 minutes; 3-point start/middle/end 10-second decode slices for longer videos).
   - **Quality (RF):** Constant quality target (`18 / 20 / 22 / 24` for H.264 & HEVC; `24 / 28 / 32 / 36` for AV1; lower = higher quality/larger file).
   - **Preset:** `Fast`, `Medium` *(default)*, or `Slow` (mapped automatically to `fast/medium/slow` for `x264`/`x265_10bit` and numeric `8/6/4` for `svt_av1_10bit`).
   - **Min Savings Guard:** Minimum percentage reduction (`0%`, `5%`, `10%`, `20%`) required to accept the new encode. If the converted file does not beat this threshold, it is discarded and the original is kept untouched.
   - **Auto-Crop Black Bars:** Off by default to preserve exact source framing.
   - **Include Already `<Codec>`:** Off by default so files already at the chosen target codec are skipped.
3. **Review Queue & Convert:**
   - Check/uncheck individual files in the **Queue** tab, or use **Select Convertible** / **Clear Selection**.
   - Click **Convert & Verify** to start. Monitor live phase badges (`Staging`, `Encoding`, `Verifying`, `Finalizing`) and progress bars, or click **Stop** at any time to cancel cleanly.
4. **Inspect & Export Savings:**
   - Open the **Savings Report** tab (opened automatically when a batch finishes with conversions) to view the before/after delta bars, verification verdicts, and lifetime totals.
   - Use **Copy Report**, **Export MD...**, or **Export CSV...** to save or share the delta summary.

---

## Post-Encode Verification & Safety Guarantees

No original file is ever overwritten or deleted unless **every** check passes in sequence:

| Stage | Check Performed | On Failure |
| --- | --- | --- |
| **1. Output Exists** | Staged output `.mkv` exists and is `> 0` bytes | Temp deleted, original untouched |
| **2. Stream Probe** | `ffprobe` parses container and streams cleanly | Temp deleted, original untouched |
| **3. Codec & Resolution** | Primary video stream matches selected target (`h264`, `hevc`, or `av1`) with `width > 0 && height > 0` | Temp deleted, original untouched |
| **4. Duration Match** | `|out_duration - orig_duration| <= max(5s, 2% of orig)` | Temp deleted, original untouched |
| **5. Audio & Subtitle Integrity** | Exact audio track count preserved (`out >= orig`), and exact subtitle track count preserved when `Copy All (Soft)` is enabled | Temp deleted, original untouched |
| **6. Deep Decode** *(when enabled)* | `ffmpeg -v error -xerror` decodes video frames with zero errors | Temp deleted, original untouched |
| **7. Min Savings Guard** | Size savings `% >= min_savings_pct` | Marked `Kept Orig`, temp deleted, original untouched |
| **8. Copy-Back Check** | Copied `.hevc_tmp_<name>.mkv` on target filesystem matches exact staged byte size | Temp deleted, original untouched |
| **9. Atomic Swap** | Same-name `.mkv` renames original to `.hevc_bak` before moving new `.mkv` in place (auto-rollback if rename fails); sibling `.mkv` collision for non-MKV sources is refused up front | Original restored / untouched |

---

## Files & Data Locations

| Path | Purpose |
| --- | --- |
| `~/.config/ribbonmux/settings.json` | Saved user preferences (last directory, encoder engine, codec, quality, preset, verification, policy, and theme) |
| `~/.cache/ribbonmux/work_<pid>/` | Temporary local staging directory (cleaned up automatically after each batch) |
| `~/.local/state/ribbonmux/history.json` | Persistent lifetime conversion & byte-savings history |
| `~/.local/state/ribbonmux/logs/<backend>_<ts>.log` | Detailed HandBrakeCLI / FFmpeg stderr logs for each run |

---

## Project Layout

```text
ribbonmux/
├── Cargo.toml             # Crate manifest pinned to anomalyco/rune rev 63b38b7 (MIT)
├── LICENSE                # MIT License
├── rust-toolchain.toml    # Pins Rust 1.99.1 for Rune compatibility
├── README.md              # User & build documentation
├── docs/
│   └── ARCHITECTURE.md    # Internal design, concurrency & testing guide
└── src/
    ├── main.rs            # Rune App/AppSpec entry point, demo scenes & headless UI tests
    ├── media.rs           # Discovery, ffprobe, HandBrake/FFmpeg/VAAPI runners, verification & safe swap
    ├── state.rs           # AppState, background workers, cancellation & history persistence
    └── views.rs           # Rune + rune-kit UI views (sidebar, KPIs, queue, encoding options, report, modal)
```

---

## Headless UI Snapshots (Development)

Debug builds include Rune's built-in deterministic snapshot tooling with named demo scenes (`default`, `encoding`, `encoding-av1`, `encoding-gpu`, `report`, `light`):

```bash
cargo build
./target/debug/ribbonmux --scene default      --snap /tmp/queue.png --scale 1
./target/debug/ribbonmux --scene encoding     --snap /tmp/encoding.png --scale 1
./target/debug/ribbonmux --scene encoding-gpu --snap /tmp/encoding-gpu.png --scale 1
./target/debug/ribbonmux --scene report       --snap /tmp/report.png --scale 1
./target/debug/ribbonmux --scene light        --snap /tmp/light.png --scale 1
```

---

## Troubleshooting

- **`No HB` badge in the sidebar:** Install HandBrakeCLI natively or install the Flathub HandBrake Flatpak (`flatpak install flathub fr.handbrake.ghb`), or switch **Encoder Engine** to `FFmpeg` / `VAAPI GPU`. Restart `ribbonmux` to re-detect the toolchain.
- **`SMB share is not mounted locally`:** Mount the share first with `gio mount smb://user@host/share` (or mount via kernel CIFS under `/mnt/...`), then re-click **Analyze**.
- **Encoder exited with a non-zero code:** Check the **Logs** tab for the exact log path under `~/.local/state/ribbonmux/logs/`. Your original file is always left untouched on encode failure.
- **See also:** [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for architecture details, concurrency design, and test coverage.
