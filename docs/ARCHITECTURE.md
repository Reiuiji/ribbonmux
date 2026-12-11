# Architecture & Developer Guide

**RibbonMux** (`ribbonmux`) is a single-crate Rust 2024 desktop application (`#![forbid(unsafe_code)]`, MIT licensed) built on `anomalyco/rune` and `rune-kit`. All I/O, probing, transcoding, and verification run off the UI thread so the Rune event loop stays responsive at all times.

---

## Module Overview

### `src/media.rs` — Pure Media & Verification Engine
Contains zero UI or Rune dependencies so it can be unit-tested and exercised independently:
- **Toolchain Detection (`ToolChain::detect`):** Checks `PATH` first, then Flatpak (`fr.handbrake.ghb`), then `distrobox-host-exec` wrappers for `HandBrakeCLI`, `ffprobe`, and `ffmpeg`.
- **Path Resolution (`resolve_target_path`):** Expands `~` and canonicalizes local paths; resolves `smb://[user@]host/share[/subpath]` URIs against GVFS (`/run/user/<uid>/gvfs`) and kernel CIFS entries in `/proc/mounts`.
- **Discovery (`discover_videos`):** Recursive `walkdir` traversal sorted by filename, skipping hidden directories, NAS recycle bins (`#recycle`, `@eaDir`, `.Trash-1000`), temp files (`.hevc_tmp*`), and backups (`*.hevc_bak`).
- **Probing (`ffprobe_file`):** Invokes `ffprobe -v error -print_format json -show_format -show_streams`, ignoring `attached_pic` cover-art video streams so album art is never misidentified as the primary video track.
- **Encoding (`TargetCodec`, `build_handbrake_args`, `run_handbrake_with_progress`):**
  - Supports three encoding mediums via `TargetCodec`: `H264` (`x264`, `fast/medium/slow`, omits `--hdr-dynamic-metadata`), `Hevc` (`x265_10bit`, `fast/medium/slow`, HDR metadata), and `Av1` (`svt_av1_10bit`, numeric presets `8/6/4`, RF scale `24/28/32/36`, HDR metadata).
  - Injects `--filesystem=<work_dir>` automatically when invoking HandBrakeCLI via Flatpak.
  - Encodes to `av_mkv` with `--vfr`, `--comb-detect --decomb`, `--markers`, `--all-audio -E copy` (with `AUDIO_COPY_MASK` and `av_aac` fallback), and `--all-subtitles --subtitle-burned=none`.
  - Parses `\r`/`\n`-delimited progress lines (`Encoding: task 1 of 1, 45.23 % (120.50 fps, ... ETA ...)`) throttled to ~200 ms UI updates.
- **Verification (`verify_output`):** Enforces container/stream/codec/dimension/duration/audio checks, optional `ffmpeg -v error -xerror` decode checks (`DeepDecode`: full decode for clips `<= 180s`, 3-point 10s slices at `0%`, `50%`, `end-12s` for longer files), and minimum savings percentage.
- **Atomic Finalization (`safe_finalize_output`):**
  - Copies staged output to `.hevc_tmp_<target>.mkv` beside the source and verifies exact byte count (`copy_with_verify`).
  - Best-effort preserves the source file's modification timestamp (`set_modified`) so media servers (Plex/Jellyfin) don't re-flag migrated files as newly added.
  - Uses rename-with-rollback (`.hevc_bak` temporary swap on same-path `.mkv` targets) and refuses to clobber an existing sibling `.mkv` when converting a non-MKV source.

### `src/state.rs` — Application State & Background Workers
- Owns `AppState`, `ConvertConfig`, queued `MediaItem` entries, `ActiveJob`, `session_records`, `history_records`, and bounded activity `logs`.
- **Thread-to-UI Bridge:** Background worker threads (`start_analyze`, `start_conversion_now`) push incremental progress and results via `AppHandle::update(move |s, tx| { ... tx.instant(); })`.
- **Safe Cancellation (zero `unsafe`):**
  - Shared `Arc<AtomicBool>` (`stop_flag`) signals workers to abort cleanly between phases or mid-encode.
  - Active HandBrakeCLI `std::process::Child` is stored in `Arc<Mutex<Option<Child>>>` after taking its `stdout` pipe, allowing the UI **Stop** button to call `child.kill()` safely and immediately.
- **Persistence:** Saves lifetime conversion history atomically (`.json.tmp` → rename) to `~/.local/state/hevc-migrator/history.json`.

### `src/views.rs` — Rune + `rune-kit` UI
- Pure declarative `view(s: &AppState, cx: &mut Cx<AppState>) -> El`.
- Follows Rune's neutral kit tokens with explicit semantic accents (blue for new HEVC footprint & convertible badges, green for verified/reclaimed storage, amber for warnings/deleted-original tags, red for errors/destructive confirmation).
- Implements native file dialogs via `Tx::open_folder` and `Tx::save_file`, clipboard copy via `Tx::copy`, drag-and-drop via `on_drop_hover` / `on_drop_files`, and a modal confirmation dialog (`confirm_delete_modal`) gating `OriginalPolicy::DeleteAfterVerify`.

### `src/main.rs` — Entry Point & Headless Tests
- Configures `AppSpec` with deterministic demo scenes (`default`, `report`, `light`), window dimensions (`1180x760`), system color scheme tracking, and OS file-open handlers.
- Houses headless UI integration tests exercising Rune's `Runtime` + AccessKit accessibility tree (`find_by_label`, `rt.find`, `rt.pointer_down`/`up`).

---

## Testing Strategy

Run the full test suite with:

```bash
cargo test
```

| Test | What It Verifies |
| --- | --- |
| `media::tests::parses_handbrake_progress_lines` | HandBrakeCLI `%`, FPS, and ETA stdout parsing |
| `media::tests::formats_bytes_and_durations_cleanly` | Signed/unsigned human-readable byte and duration formatting |
| `media::tests::builds_flatpak_handbrake_args_with_filesystem_grant` | Flatpak `--filesystem=<work_dir>` injection before app ID and codec/stream flags |
| `media::tests::safe_finalize_keeps_and_deletes_originals_safely` | `KeepOriginal` (`.hevc_bak`) and `DeleteAfterVerify` atomic swap for both `.mkv` and `.mp4` sources |
| `media::tests::real_handbrake_convert_and_deep_verify_end_to_end` | Real `ffmpeg` H.264+AAC clip → real HandBrakeCLI `x265_10bit` encode → `DeepDecode` verification pass → corrupt `.mkv` rejection → verified delete & swap |
| `tests::headless_tabs_and_delete_confirmation_modal` | Headless Rune UI interaction across `Queue`, `Savings Report`, `Logs`, and the `Delete Verified` confirmation modal |

---

## Building Documentation Locally

Generate rustdoc HTML for the crate:

```bash
cargo doc --no-deps
```
