//! Application state, background scan/conversion workers, cancellation controls,
//! and persistent lifetime savings history.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rune::{AppHandle, ColorScheme, TextEdit};
use serde::{Deserialize, Serialize};

use crate::media::{
    AudioMode, BitDepth, ContainerFormat, ConvertConfig, EncodeBackend, EncoderPreset,
    EncoderProfile, EncoderTune, FrameRateCap, HistoryRecord, MaxResolution, MountInfo,
    OriginalPolicy, ProResProfile, ProbeInfo, QualityPreset, StagingMode, SubtitleMode,
    TargetCodec, ToolChain, VerifyMode, VerifyOutcome, build_ffmpeg_args, build_handbrake_args,
    copy_with_verify, detect_mount_info, discover_videos, ffprobe_file, format_bytes,
    format_bytes_signed, format_duration, generate_csv_report, generate_markdown_report,
    in_place_temp_path, resolve_target_path, run_ffmpeg_with_progress, run_handbrake_with_progress,
    safe_finalize_output, should_use_in_place, unix_timestamp_now, verify_output,
};
use crate::stats::{SystemStats, TelemetryReader};

const MAX_LOG_LINES: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveTab {
    #[default]
    Queue,
    Encoding,
    Report,
    Logs,
    Stats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncodingSubTab {
    #[default]
    Video,
    Dimensions,
    AudioSubs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemStatus {
    Convertible,
    AlreadyEfficient,
    TooSmall,
    ProbeError(String),
    Staging,
    Encoding { pct_tenths: u16, detail: String },
    Verifying,
    Finalizing,
    Converted {
        new_bytes: u64,
        saved_bytes: i64,
        savings_pct_tenths: i32,
        verify_summary: String,
        original_deleted: bool,
        output_name: String,
    },
    KeptOriginal {
        reason: String,
    },
    Failed {
        reason: String,
    },
}

impl ItemStatus {
    pub fn is_queueable(&self, force_reencode: bool) -> bool {
        match self {
            Self::Convertible => true,
            Self::AlreadyEfficient => force_reencode,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MediaItem {
    pub path: PathBuf,
    pub rel_path: String,
    pub probe: Option<ProbeInfo>,
    pub selected: bool,
    pub status: ItemStatus,
}

impl MediaItem {
    pub fn orig_bytes(&self) -> u64 {
        self.probe.as_ref().map(|p| p.size_bytes).unwrap_or(0)
    }
}

#[derive(Debug, Clone)]
pub struct ActiveJob {
    pub phase_label: String,
    pub current_file: String,
    pub done_count: usize,
    pub total_count: usize,
    pub file_pct: f32,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct SavingsSummary {
    pub converted_count: usize,
    pub kept_count: usize,
    pub failed_count: usize,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub saved_bytes: i64,
    pub savings_pct: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AppearancePref {
    #[default]
    System,
    Light,
    Dark,
}

impl From<ColorScheme> for AppearancePref {
    fn from(s: ColorScheme) -> Self {
        match s {
            ColorScheme::System => Self::System,
            ColorScheme::Light => Self::Light,
            ColorScheme::Dark => Self::Dark,
        }
    }
}

impl From<AppearancePref> for ColorScheme {
    fn from(p: AppearancePref) -> Self {
        match p {
            AppearancePref::System => Self::System,
            AppearancePref::Light => Self::Light,
            AppearancePref::Dark => Self::Dark,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PersistedSettings {
    pub target_dir: String,
    pub config: ConvertConfig,
    pub appearance: AppearancePref,
}

pub fn load_saved_appearance() -> ColorScheme {
    load_settings_from_path(&settings_path())
        .map(|s| ColorScheme::from(s.appearance))
        .unwrap_or(ColorScheme::System)
}

#[derive(Debug, Clone)]
pub enum TreeRow {
    Dir {
        key: String,
        name: String,
        depth: usize,
        expanded: bool,
        total_files: usize,
        convertible_files: usize,
        selected_convertible: usize,
        already_files: usize,
        converted_files: usize,
        total_bytes: u64,
    },
    File {
        item_idx: usize,
        depth: usize,
        file_name: String,
    },
}

pub struct AppState {
    pub app_handle: Option<AppHandle<AppState>>,
    pub persist_enabled: bool,
    pub tools: ToolChain,
    pub target_input: TextEdit,
    pub extra_encopts_input: TextEdit,
    pub resolved_root: Option<PathBuf>,
    pub resolved_mount: Option<MountInfo>,
    pub config: ConvertConfig,
    pub tab: ActiveTab,
    pub encoding_sub_tab: EncodingSubTab,
    pub appearance: ColorScheme,
    pub items: Vec<MediaItem>,
    pub collapsed_dirs: HashSet<String>,
    pub active_job: Option<ActiveJob>,
    pub stop_flag: Arc<AtomicBool>,
    pub active_child: Arc<Mutex<Option<Child>>>,
    pub confirm_delete_modal: bool,
    pub status_banner: Option<(bool, String)>,
    pub drop_hover: bool,
    pub session_records: Vec<HistoryRecord>,
    pub history_records: Vec<HistoryRecord>,
    pub system_stats: SystemStats,
    pub logs: Vec<String>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            app_handle: None,
            persist_enabled: false,
            tools: ToolChain {
                handbrake: None,
                ffprobe: None,
                ffmpeg: None,
                vaapi_device: None,
                vaapi_gpu_name: None,
                nvenc_gpu_name: None,
            },
            target_input: TextEdit::default(),
            extra_encopts_input: TextEdit::default(),
            resolved_root: None,
            resolved_mount: None,
            config: ConvertConfig::default(),
            tab: ActiveTab::Queue,
            encoding_sub_tab: EncodingSubTab::Video,
            appearance: ColorScheme::System,
            items: Vec::new(),
            collapsed_dirs: HashSet::new(),
            active_job: None,
            stop_flag: Arc::new(AtomicBool::new(false)),
            active_child: Arc::new(Mutex::new(None)),
            confirm_delete_modal: false,
            status_banner: None,
            drop_hover: false,
            session_records: Vec::new(),
            history_records: Vec::new(),
            system_stats: SystemStats::default(),
            logs: vec!["RibbonMux ready. Point to a media directory and click Analyze.".into()],
        }
    }
}

impl AppState {
    pub fn load_live(app_handle: Option<AppHandle<AppState>>) -> Self {
        let tools = ToolChain::detect();
        let history_records = load_history();
        let preferred_gpu = tools
            .vaapi_gpu_name
            .clone()
            .or_else(|| tools.nvenc_gpu_name.clone());
        let has_nvenc = tools.nvenc_gpu_name.is_some();

        let mut s = Self {
            app_handle: app_handle.clone(),
            persist_enabled: true,
            tools,
            history_records,
            ..Self::default()
        };

        if let Some(handle) = app_handle {
            std::thread::spawn(move || {
                let mut reader = TelemetryReader::new(preferred_gpu, has_nvenc);
                let mut stats = SystemStats::default();
                // Short initial sleep so first /proc/stat delta is non-zero right after launch
                std::thread::sleep(Duration::from_millis(250));
                loop {
                    reader.sample_into(&mut stats);
                    let snap = stats.clone();
                    handle.update(move |state, tx| {
                        state.system_stats = snap;
                        tx.instant();
                    });
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
        }

        // Restore previously saved settings (directory, codec, backend, quality, policy, theme)
        let restored = load_settings_from_path(&settings_path());
        if let Some(saved) = restored {
            s.config = saved.config;
            s.appearance = ColorScheme::from(saved.appearance);
            if !s.config.extra_encopts.is_empty() {
                s.extra_encopts_input = TextEdit::new(s.config.extra_encopts.clone());
            }
            if !saved.target_dir.trim().is_empty() {
                s.target_input = TextEdit::new(saved.target_dir.clone());
                if let Ok(resolved) = resolve_target_path(&saved.target_dir) {
                    s.resolved_mount = Some(detect_mount_info(&resolved));
                    s.resolved_root = Some(resolved);
                }
            }
            s.log(format!(
                "Restored saved settings from {}",
                settings_path().display()
            ));
        }

        if s.target_input.text.trim().is_empty() {
            if let Ok(home) = std::env::var("HOME") {
                let videos = PathBuf::from(&home).join("Videos");
                if videos.is_dir() {
                    s.target_input = TextEdit::new(videos.display().to_string());
                } else {
                    s.target_input = TextEdit::new(home);
                }
            }
        }

        s.log(format!("HandBrakeCLI: {}", s.tools.handbrake_display()));
        s.log(format!(
            "ffprobe: {}",
            s.tools
                .ffprobe
                .as_ref()
                .map(|c| c.join(" "))
                .unwrap_or_else(|| "Not found".into())
        ));
        s.log(format!(
            "ffmpeg: {}",
            s.tools
                .ffmpeg
                .as_ref()
                .map(|c| c.join(" "))
                .unwrap_or_else(|| "Not found".into())
        ));
        if let Some(ref dev) = s.tools.vaapi_device {
            s.log(format!(
                "GPU VAAPI: {} ({dev})",
                s.tools.gpu_label_for(EncodeBackend::FfmpegVaapi)
            ));
        }
        if let Some(ref nv) = s.tools.nvenc_gpu_name {
            s.log(format!("GPU NVENC: {nv}"));
        }
        s
    }

    pub fn demo_state() -> Self {
        let mut s = Self::default();
        s.tools = ToolChain {
            handbrake: Some(vec![
                "flatpak".into(),
                "run".into(),
                "--command=HandBrakeCLI".into(),
                "fr.handbrake.ghb".into(),
            ]),
            ffprobe: Some(vec!["ffprobe".into()]),
            ffmpeg: Some(vec!["ffmpeg".into()]),
            vaapi_device: Some("/dev/dri/renderD128".into()),
            vaapi_gpu_name: Some("AMD Radeon RX 9070 XT".into()),
            nvenc_gpu_name: Some("NVIDIA GeForce RTX 4080".into()),
        };
        s.target_input = TextEdit::new("/media/TV-Shows");
        s.resolved_root = Some(PathBuf::from("/media/TV-Shows"));
        s.resolved_mount = Some(MountInfo {
            fstype: "btrfs".into(),
            is_local: true,
        });
        s.items = vec![
            MediaItem {
                path: PathBuf::from("/media/TV-Shows/Season 1/Episode01.mkv"),
                rel_path: "Season 1/Episode01.mkv".into(),
                probe: Some(ProbeInfo {
                    video_codec: "h264".into(),
                    width: 1920,
                    height: 1080,
                    duration_secs: 2540.0,
                    audio_streams: 2,
                    subtitle_streams: 3,
                    size_bytes: 2_650_000_000,
                    bit_rate: 8_300_000,
                }),
                selected: true,
                status: ItemStatus::Converted {
                    new_bytes: 1_190_000_000,
                    saved_bytes: 1_460_000_000,
                    savings_pct_tenths: 551,
                    verify_summary: "codec=hevc · 1920x1080 · dur=2540.0s · audio=2 · decode=3pt-ok"
                        .into(),
                    original_deleted: true,
                    output_name: "Episode01.mkv".into(),
                },
            },
            MediaItem {
                path: PathBuf::from("/media/TV-Shows/Season 1/Episode02.mp4"),
                rel_path: "Season 1/Episode02.mp4".into(),
                probe: Some(ProbeInfo {
                    video_codec: "h264".into(),
                    width: 1920,
                    height: 1080,
                    duration_secs: 2610.0,
                    audio_streams: 1,
                    subtitle_streams: 1,
                    size_bytes: 2_120_000_000,
                    bit_rate: 6_500_000,
                }),
                selected: true,
                status: ItemStatus::Convertible,
            },
            MediaItem {
                path: PathBuf::from("/media/TV-Shows/Season 2/Episode01.mkv"),
                rel_path: "Season 2/Episode01.mkv".into(),
                probe: Some(ProbeInfo {
                    video_codec: "hevc".into(),
                    width: 1920,
                    height: 1080,
                    duration_secs: 2500.0,
                    audio_streams: 2,
                    subtitle_streams: 2,
                    size_bytes: 980_000_000,
                    bit_rate: 3_100_000,
                }),
                selected: false,
                status: ItemStatus::AlreadyEfficient,
            },
            MediaItem {
                path: PathBuf::from("/media/TV-Shows/Season 2/Episode02.mkv"),
                rel_path: "Season 2/Episode02.mkv".into(),
                probe: Some(ProbeInfo {
                    video_codec: "h264".into(),
                    width: 1920,
                    height: 1080,
                    duration_secs: 2740.0,
                    audio_streams: 2,
                    subtitle_streams: 2,
                    size_bytes: 3_480_000_000,
                    bit_rate: 10_100_000,
                }),
                selected: true,
                status: ItemStatus::Convertible,
            },
        ];
        s.session_records = vec![HistoryRecord {
            timestamp_unix: 1_765_400_000,
            file_name: "Season 1/Episode01.mkv".into(),
            source_path: "/media/TV-Shows/Season 1/Episode01.mkv".into(),
            output_path: "/media/TV-Shows/Season 1/Episode01.mkv".into(),
            orig_codec: "h264".into(),
            target_codec: "hevc".into(),
            orig_bytes: 2_650_000_000,
            new_bytes: 1_190_000_000,
            saved_bytes: 1_460_000_000,
            savings_pct: 55.1,
            elapsed_secs: 184.0,
            verify_summary: "codec=hevc · 1920x1080 · dur=2540.0s · audio=2 · decode=3pt-ok".into(),
            original_deleted: true,
            rf: 22.0,
            preset: "medium".into(),
        }];
        s.history_records = s.session_records.clone();
        s.system_stats = SystemStats::demo_stats();
        s.logs.push("[demo] Analyzed 3 video files (1 convertible, 1 already HEVC, 1 converted).".into());
        s
    }

    pub fn is_busy(&self) -> bool {
        self.active_job.is_some()
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.logs.push(line.into());
        if self.logs.len() > MAX_LOG_LINES {
            let drain = self.logs.len() - MAX_LOG_LINES;
            self.logs.drain(0..drain);
        }
    }

    pub fn set_banner(&mut self, is_err: bool, msg: impl Into<String>) {
        self.status_banner = Some((is_err, msg.into()));
    }

    pub fn set_target_dir(&mut self, path: PathBuf) {
        let dir = if path.is_file() {
            path.parent().map(Path::to_path_buf).unwrap_or(path)
        } else {
            path
        };
        self.target_input = TextEdit::new(dir.display().to_string());
        self.resolved_mount = Some(detect_mount_info(&dir));
        self.resolved_root = Some(dir);
        self.persist_settings();
    }

    pub fn set_staging_mode(&mut self, mode: StagingMode) {
        self.config.staging_mode = mode;
        self.persist_settings();
    }

    pub fn effective_in_place_for_root(&self) -> bool {
        match self.config.staging_mode {
            StagingMode::InPlace => true,
            StagingMode::LocalCache => false,
            StagingMode::Auto => self
                .resolved_mount
                .as_ref()
                .map(|m| m.is_local)
                .unwrap_or(true),
        }
    }

    pub fn has_subfolders(&self) -> bool {
        self.items
            .iter()
            .any(|i| i.rel_path.contains('/') || i.rel_path.contains('\\'))
    }

    pub fn toggle_dir_expand(&mut self, key: String) {
        if !self.collapsed_dirs.remove(&key) {
            self.collapsed_dirs.insert(key);
        }
    }

    pub fn expand_all_dirs(&mut self) {
        self.collapsed_dirs.clear();
    }

    pub fn collapse_all_dirs(&mut self) {
        self.collapsed_dirs.clear();
        for item in &self.items {
            let norm = item.rel_path.replace('\\', "/");
            let parts: Vec<&str> = norm.split('/').collect();
            if parts.len() > 1 {
                let mut prefix = String::new();
                for seg in &parts[..parts.len() - 1] {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(seg);
                    self.collapsed_dirs.insert(prefix.clone());
                }
            }
        }
    }

    pub fn toggle_dir_selection(&mut self, dir_key: &str) {
        let force = self.config.force_reencode;
        let prefix = format!("{dir_key}/");
        let any_unselected = self.items.iter().any(|item| {
            let norm = item.rel_path.replace('\\', "/");
            norm.starts_with(&prefix) && item.status.is_queueable(force) && !item.selected
        });
        for item in &mut self.items {
            let norm = item.rel_path.replace('\\', "/");
            if norm.starts_with(&prefix) && item.status.is_queueable(force) {
                item.selected = any_unselected;
            }
        }
    }

    pub fn build_queue_tree(&self) -> Vec<TreeRow> {
        #[derive(Default)]
        struct DirAgg {
            total_files: usize,
            convertible_files: usize,
            selected_convertible: usize,
            already_files: usize,
            converted_files: usize,
            total_bytes: u64,
            child_dirs: BTreeMap<String, String>,
            direct_files: Vec<(usize, String)>,
        }

        let force = self.config.force_reencode;
        let mut dirs: BTreeMap<String, DirAgg> = BTreeMap::new();
        dirs.insert(String::new(), DirAgg::default());

        for (idx, item) in self.items.iter().enumerate() {
            let norm = item.rel_path.replace('\\', "/");
            let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
            let file_name = parts.last().copied().unwrap_or(norm.as_str()).to_string();
            let queueable = item.status.is_queueable(force);
            let is_already = matches!(item.status, ItemStatus::AlreadyEfficient);
            let is_converted = matches!(item.status, ItemStatus::Converted { .. });
            let sz = item.orig_bytes();

            let mut cur_key = String::new();
            for seg in &parts[..parts.len().saturating_sub(1)] {
                let next_key = if cur_key.is_empty() {
                    (*seg).to_string()
                } else {
                    format!("{cur_key}/{seg}")
                };
                dirs.entry(cur_key.clone())
                    .or_default()
                    .child_dirs
                    .insert((*seg).to_string(), next_key.clone());
                let agg = dirs.entry(next_key.clone()).or_default();
                agg.total_files += 1;
                agg.total_bytes += sz;
                if queueable {
                    agg.convertible_files += 1;
                    if item.selected {
                        agg.selected_convertible += 1;
                    }
                }
                if is_already {
                    agg.already_files += 1;
                }
                if is_converted {
                    agg.converted_files += 1;
                }
                cur_key = next_key;
            }

            dirs.entry(cur_key)
                .or_default()
                .direct_files
                .push((idx, file_name));
        }

        fn emit(
            dir_key: &str,
            depth: usize,
            dirs: &BTreeMap<String, DirAgg>,
            collapsed: &HashSet<String>,
            out: &mut Vec<TreeRow>,
        ) {
            let Some(node) = dirs.get(dir_key) else {
                return;
            };
            for (name, child_key) in &node.child_dirs {
                let Some(cagg) = dirs.get(child_key) else {
                    continue;
                };
                let expanded = !collapsed.contains(child_key);
                out.push(TreeRow::Dir {
                    key: child_key.clone(),
                    name: name.clone(),
                    depth,
                    expanded,
                    total_files: cagg.total_files,
                    convertible_files: cagg.convertible_files,
                    selected_convertible: cagg.selected_convertible,
                    already_files: cagg.already_files,
                    converted_files: cagg.converted_files,
                    total_bytes: cagg.total_bytes,
                });
                if expanded {
                    emit(child_key, depth + 1, dirs, collapsed, out);
                }
            }
            for (idx, fname) in &node.direct_files {
                out.push(TreeRow::File {
                    item_idx: *idx,
                    depth,
                    file_name: fname.clone(),
                });
            }
        }

        let mut rows = Vec::with_capacity(self.items.len() + dirs.len());
        emit("", 0, &dirs, &self.collapsed_dirs, &mut rows);
        rows
    }

    pub fn set_appearance(&mut self, scheme: ColorScheme) {
        self.appearance = scheme;
        self.persist_settings();
    }

    pub fn snapshot_settings(&self) -> PersistedSettings {
        PersistedSettings {
            target_dir: self.target_input.text.trim().to_string(),
            config: self.effective_config(),
            appearance: AppearancePref::from(self.appearance),
        }
    }

    pub fn persist_settings(&self) {
        if !self.persist_enabled {
            return;
        }
        let snap = self.snapshot_settings();
        std::thread::spawn(move || {
            let _ = save_settings_to_path(&settings_path(), &snap);
        });
    }

    pub fn selected_convertible_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.selected && i.status.is_queueable(self.config.force_reencode))
            .count()
    }

    pub fn selected_convertible_bytes(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.selected && i.status.is_queueable(self.config.force_reencode))
            .map(MediaItem::orig_bytes)
            .sum()
    }

    pub fn codec_breakdown(&self) -> Vec<(String, usize, u64)> {
        let mut map: BTreeMap<String, (usize, u64)> = BTreeMap::new();
        for item in &self.items {
            if let Some(ref p) = item.probe {
                let entry = map.entry(p.video_codec.clone()).or_insert((0, 0));
                entry.0 += 1;
                entry.1 += p.size_bytes;
            }
        }
        let mut vec: Vec<(String, usize, u64)> = map
            .into_iter()
            .map(|(codec, (cnt, sz))| (codec, cnt, sz))
            .collect();
        vec.sort_by(|a, b| b.2.cmp(&a.2));
        vec
    }

    pub fn session_summary(&self) -> SavingsSummary {
        let mut sum = SavingsSummary::default();
        for item in &self.items {
            match &item.status {
                ItemStatus::Converted { new_bytes, .. } => {
                    sum.converted_count += 1;
                    sum.before_bytes += item.orig_bytes();
                    sum.after_bytes += *new_bytes;
                }
                ItemStatus::KeptOriginal { .. } => {
                    sum.kept_count += 1;
                }
                ItemStatus::Failed { .. } => {
                    sum.failed_count += 1;
                }
                _ => {}
            }
        }
        sum.saved_bytes = sum.before_bytes as i64 - sum.after_bytes as i64;
        sum.savings_pct = if sum.before_bytes > 0 {
            (sum.saved_bytes as f64 / sum.before_bytes as f64) * 100.0
        } else {
            0.0
        };
        sum
    }

    pub fn lifetime_summary(&self) -> SavingsSummary {
        let mut sum = SavingsSummary::default();
        for r in &self.history_records {
            sum.converted_count += 1;
            sum.before_bytes += r.orig_bytes;
            sum.after_bytes += r.new_bytes;
        }
        sum.saved_bytes = sum.before_bytes as i64 - sum.after_bytes as i64;
        sum.savings_pct = if sum.before_bytes > 0 {
            (sum.saved_bytes as f64 / sum.before_bytes as f64) * 100.0
        } else {
            0.0
        };
        sum
    }

    pub fn select_all_convertible(&mut self) {
        let force = self.config.force_reencode;
        for item in &mut self.items {
            if item.status.is_queueable(force) {
                item.selected = true;
            }
        }
    }

    pub fn select_none(&mut self) {
        for item in &mut self.items {
            item.selected = false;
        }
    }

    pub fn toggle_item(&mut self, idx: usize) {
        if let Some(item) = self.items.get_mut(idx) {
            if item.status.is_queueable(self.config.force_reencode) {
                item.selected = !item.selected;
            }
        }
    }

    pub fn set_backend(&mut self, backend: EncodeBackend) {
        if self.config.backend == backend {
            return;
        }
        let prev = self.config.backend;
        self.config.backend = backend;
        if prev.is_gpu() || backend.is_gpu() {
            self.config.rf =
                ConvertConfig::default_quality_for(backend, self.config.target_codec);
        }
        if backend.is_gpu() && self.config.target_codec == TargetCodec::H264 {
            self.config.bit_depth = BitDepth::Bit8;
        }
        self.persist_settings();
    }

    pub fn set_target_codec(&mut self, codec: TargetCodec) {
        if self.config.target_codec == codec {
            return;
        }
        self.config.target_codec = codec;
        self.config.bit_depth = if self.config.backend.is_gpu() && codec == TargetCodec::H264 {
            BitDepth::Bit8
        } else {
            codec.default_bit_depth()
        };
        self.config.rf = ConvertConfig::default_quality_for(self.config.backend, codec);
        if !codec.tune_options().contains(&self.config.tune) {
            self.config.tune = EncoderTune::None;
        }
        self.config.profile = EncoderProfile::Auto;
        // Re-classify already-scanned pending items immediately for the new target codec.
        let force = self.config.force_reencode;
        for item in &mut self.items {
            if matches!(
                item.status,
                ItemStatus::Convertible | ItemStatus::AlreadyEfficient
            ) {
                if let Some(ref probe) = item.probe {
                    if codec.should_skip_codec(&probe.video_codec) {
                        item.status = ItemStatus::AlreadyEfficient;
                        item.selected = force;
                    } else {
                        item.status = ItemStatus::Convertible;
                        item.selected = true;
                    }
                }
            }
        }
        if codec == TargetCodec::ProRes && self.config.min_savings_pct > 0.0 {
            self.config.min_savings_pct = 0.0;
        }
        self.persist_settings();
    }

    pub fn apply_quality_preset(&mut self, preset: QualityPreset) {
        self.config.apply_quality_preset(preset);
        self.persist_settings();
        self.set_banner(
            false,
            format!(
                "Applied {} preset ({} {} · {} {:.0} · {}).",
                preset.title(),
                self.config.target_codec.label(),
                self.config.effective_bit_depth().label(),
                self.config.quality_metric_label(),
                self.config.rf,
                self.config.preset_summary()
            ),
        );
    }

    pub fn set_prores_profile(&mut self, profile: ProResProfile) {
        self.config.prores_profile = profile;
        self.persist_settings();
    }

    pub fn set_max_resolution(&mut self, res: MaxResolution) {
        self.config.max_resolution = res;
        self.persist_settings();
    }

    pub fn set_frame_rate_cap(&mut self, cap: FrameRateCap) {
        self.config.frame_rate_cap = cap;
        self.persist_settings();
    }

    pub fn set_bit_depth(&mut self, depth: BitDepth) {
        self.config.bit_depth = depth;
        // Reset profile to Auto if current profile isn't valid for the new bit depth
        let valid_profiles = self.config.target_codec.profile_options(depth);
        if !valid_profiles.iter().any(|(p, _)| *p == self.config.profile) {
            self.config.profile = EncoderProfile::Auto;
        }
        self.persist_settings();
    }

    pub fn set_container(&mut self, container: ContainerFormat) {
        self.config.container = container;
        self.persist_settings();
    }

    pub fn set_tune(&mut self, tune: EncoderTune) {
        self.config.tune = tune;
        self.persist_settings();
    }

    pub fn set_profile(&mut self, profile: EncoderProfile) {
        self.config.profile = profile;
        self.persist_settings();
    }

    pub fn set_av1_film_grain(&mut self, grain: u8) {
        self.config.av1_film_grain = grain;
        self.persist_settings();
    }

    pub fn set_audio_mode(&mut self, mode: AudioMode) {
        self.config.audio_mode = mode;
        self.persist_settings();
    }

    pub fn set_subtitle_mode(&mut self, mode: SubtitleMode) {
        self.config.subtitle_mode = mode;
        self.persist_settings();
    }

    pub fn toggle_decomb(&mut self) {
        self.config.decomb = !self.config.decomb;
        self.persist_settings();
    }

    pub fn toggle_preserve_hdr(&mut self) {
        self.config.preserve_hdr = !self.config.preserve_hdr;
        self.persist_settings();
    }

    pub fn reset_codec_defaults(&mut self) {
        let codec = self.config.target_codec;
        let backend = self.config.backend;
        self.config.bit_depth = if backend.is_gpu() && codec == TargetCodec::H264 {
            BitDepth::Bit8
        } else {
            codec.default_bit_depth()
        };
        self.config.container = ContainerFormat::Mkv;
        self.config.rf = ConvertConfig::default_quality_for(backend, codec);
        self.config.preset = EncoderPreset::Medium;
        self.config.tune = EncoderTune::None;
        self.config.profile = EncoderProfile::Auto;
        self.config.av1_film_grain = 0;
        self.config.audio_mode = AudioMode::CopyAll;
        self.config.subtitle_mode = SubtitleMode::CopyAll;
        self.config.decomb = true;
        self.config.preserve_hdr = true;
        self.config.extra_encopts.clear();
        self.extra_encopts_input = TextEdit::default();
        self.persist_settings();
        self.set_banner(
            false,
            format!(
                "Reset {} ({}) options to recommended defaults.",
                codec.label(),
                backend.label()
            ),
        );
    }

    pub fn effective_config(&self) -> ConvertConfig {
        let mut cfg = self.config.clone();
        cfg.extra_encopts = self.extra_encopts_input.text.trim().to_string();
        cfg
    }

    pub fn set_rf(&mut self, rf: f32) {
        self.config.rf = (rf * 2.0).round() / 2.0;
    }

    pub fn set_rf_and_persist(&mut self, rf: f32) {
        self.set_rf(rf);
        self.persist_settings();
    }

    pub fn set_preset(&mut self, preset: EncoderPreset) {
        self.config.preset = preset;
        self.persist_settings();
    }

    pub fn set_original_policy(&mut self, policy: OriginalPolicy) {
        self.config.original_policy = policy;
        self.persist_settings();
    }

    pub fn set_verify_mode(&mut self, mode: VerifyMode) {
        self.config.verify_mode = mode;
        self.persist_settings();
    }

    pub fn set_min_savings(&mut self, pct: f32) {
        self.config.min_savings_pct = pct;
        self.persist_settings();
    }

    pub fn toggle_auto_crop(&mut self) {
        self.config.auto_crop = !self.config.auto_crop;
        self.persist_settings();
    }

    pub fn toggle_force_reencode(&mut self) {
        self.config.force_reencode = !self.config.force_reencode;
        let force = self.config.force_reencode;
        for item in &mut self.items {
            if matches!(item.status, ItemStatus::AlreadyEfficient) {
                item.selected = force;
            }
        }
        self.persist_settings();
    }

    pub fn request_stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Ok(mut slot) = self.active_child.lock() {
            if let Some(ref mut ch) = *slot {
                let _ = ch.kill();
            }
        }
        self.log("[!] Stop requested — cancelling active task cleanly (original untouched).");
        self.set_banner(false, "Stopping cleanly — current original remains intact.");
    }

    pub fn start_analyze(&mut self) {
        if self.is_busy() {
            return;
        }
        let raw_path = self.target_input.text.clone();
        let root = match resolve_target_path(&raw_path) {
            Ok(p) => p,
            Err(err) => {
                self.set_banner(true, err);
                return;
            }
        };

        let Some(ffprobe_cmd) = self.tools.ffprobe.clone() else {
            self.set_banner(
                true,
                "ffprobe was not found on PATH or host. Install ffmpeg to analyze videos.",
            );
            return;
        };

        self.resolved_mount = Some(detect_mount_info(&root));
        self.resolved_root = Some(root.clone());
        self.collapsed_dirs.clear();
        self.persist_settings();
        self.items.clear();
        self.session_records.clear();
        self.status_banner = None;
        self.tab = ActiveTab::Queue;
        self.stop_flag.store(false, Ordering::Relaxed);
        self.log(format!("Analyzing directory: {}", root.display()));

        let min_size_bytes = (self.config.min_size_mb * 1024.0 * 1024.0) as u64;
        let force_reencode = self.config.force_reencode;
        let target_codec = self.config.target_codec;

        let Some(handle) = self.app_handle.clone() else {
            // Synchronous fallback for headless unit tests
            let discovered = discover_videos(&root);
            let mut results = Vec::with_capacity(discovered.len());
            for path in discovered {
                results.push(probe_single_item(
                    &root,
                    path,
                    &ffprobe_cmd,
                    min_size_bytes,
                    target_codec,
                    force_reencode,
                ));
            }
            let conv_count = results
                .iter()
                .filter(|i| matches!(i.status, ItemStatus::Convertible))
                .count();
            self.items = results;
            self.set_banner(
                false,
                format!(
                    "Analyzed {} video file(s): {} convertible.",
                    self.items.len(),
                    conv_count
                ),
            );
            return;
        };

        self.active_job = Some(ActiveJob {
            phase_label: "Discovering".into(),
            current_file: root.display().to_string(),
            done_count: 0,
            total_count: 0,
            file_pct: 0.0,
            detail: "Walking directory tree...".into(),
        });

        let stop_flag = self.stop_flag.clone();
        std::thread::spawn(move || {
            let discovered = discover_videos(&root);
            let total = discovered.len();

            let _ = handle.update(move |s, tx| {
                if let Some(ref mut job) = s.active_job {
                    job.phase_label = "Probing".into();
                    job.total_count = total;
                    job.detail = format!("Found {total} video file(s)");
                }
                s.log(format!("Found {total} video file(s) — running ffprobe..."));
                tx.instant();
            });

            let mut probed = Vec::with_capacity(total);
            for (idx, path) in discovered.into_iter().enumerate() {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                let rel = path
                    .strip_prefix(&root)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| path.display().to_string());
                let rel_for_ui = rel.clone();

                let _ = handle.update(move |s, tx| {
                    if let Some(ref mut job) = s.active_job {
                        job.current_file = rel_for_ui;
                        job.done_count = idx;
                        job.total_count = total;
                        job.file_pct = if total > 0 {
                            (idx as f32 / total as f32) * 100.0
                        } else {
                            100.0
                        };
                        job.detail = format!("Probing {}/{total}", idx + 1);
                    }
                    tx.instant();
                });

                let item = probe_single_item(
                    &root,
                    path,
                    &ffprobe_cmd,
                    min_size_bytes,
                    target_codec,
                    force_reencode,
                );
                probed.push(item);
            }

            let stopped = stop_flag.load(Ordering::Relaxed);
            let conv_count = probed
                .iter()
                .filter(|i| matches!(i.status, ItemStatus::Convertible))
                .count();
            let already_count = probed
                .iter()
                .filter(|i| matches!(i.status, ItemStatus::AlreadyEfficient))
                .count();
            let conv_bytes: u64 = probed
                .iter()
                .filter(|i| matches!(i.status, ItemStatus::Convertible))
                .map(MediaItem::orig_bytes)
                .sum();

            let _ = handle.update(move |s, tx| {
                s.items = probed;
                s.active_job = None;
                let msg = if stopped {
                    format!("Scan stopped early ({} files probed).", s.items.len())
                } else {
                    format!(
                        "Analyzed {} videos for {}: {} convertible ({}), {} already up to target.",
                        s.items.len(),
                        target_codec.label(),
                        conv_count,
                        format_bytes(conv_bytes),
                        already_count
                    )
                };
                s.log(msg.clone());
                s.set_banner(false, msg);
                tx.instant();
            });
        });
    }

    pub fn request_start_conversion(&mut self) {
        if self.is_busy() {
            return;
        }
        if self.selected_convertible_count() == 0 {
            self.set_banner(
                true,
                "No convertible files selected. Analyze a directory or check files first.",
            );
            return;
        }
        if !self.tools.supports_backend(self.config.backend) {
            let msg = match self.config.backend {
                EncodeBackend::HandBrakeCpu => {
                    "HandBrakeCLI was not found (checked PATH and Flatpak fr.handbrake.ghb)."
                }
                EncodeBackend::FfmpegCpu => "ffmpeg was not found on PATH or host.",
                EncodeBackend::FfmpegVaapi => {
                    "VAAPI GPU encoding requires ffmpeg with VAAPI support and /dev/dri/renderD128."
                }
                EncodeBackend::FfmpegNvenc => {
                    "NVIDIA NVENC encoding requires an NVIDIA GPU (nvidia-smi) and ffmpeg built with NVENC."
                }
            };
            self.set_banner(true, msg);
            return;
        }
        if self.tools.ffprobe.is_none() {
            self.set_banner(
                true,
                "ffprobe is required to verify outputs before keeping or deleting originals.",
            );
            return;
        }

        if self.config.original_policy == OriginalPolicy::DeleteAfterVerify {
            self.confirm_delete_modal = true;
        } else {
            self.start_conversion_now();
        }
    }

    pub fn start_conversion_now(&mut self) {
        self.confirm_delete_modal = false;
        if self.is_busy() {
            return;
        }

        let force = self.config.force_reencode;
        let queue: Vec<(usize, PathBuf, String, ProbeInfo)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                if item.selected && item.status.is_queueable(force) {
                    item.probe
                        .clone()
                        .map(|p| (idx, item.path.clone(), item.rel_path.clone(), p))
                } else {
                    None
                }
            })
            .collect();

        if queue.is_empty() {
            self.set_banner(true, "No queueable files with valid probe info selected.");
            return;
        }

        if !self.tools.supports_backend(self.config.backend) {
            self.set_banner(
                true,
                format!("{} backend is not available.", self.config.backend.long_label()),
            );
            return;
        }

        let Some(handle) = self.app_handle.clone() else {
            self.set_banner(false, format!("Queued {} file(s) for conversion.", queue.len()));
            return;
        };

        let tools = self.tools.clone();
        let cfg = self.effective_config();
        self.persist_settings();
        let stop_flag = self.stop_flag.clone();
        let active_child = self.active_child.clone();
        stop_flag.store(false, Ordering::Relaxed);

        let total = queue.len();
        self.active_job = Some(ActiveJob {
            phase_label: "Starting".into(),
            current_file: queue[0].2.clone(),
            done_count: 0,
            total_count: total,
            file_pct: 0.0,
            detail: format!("0 / {total} files"),
        });
        self.status_banner = None;
        self.log(format!(
            "Starting batch: {total} file(s), {} via {} ({}) {} {:.1}, preset={}, verify={}, policy={}",
            cfg.active_encoder_name(),
            cfg.backend.long_label(),
            cfg.container.label(),
            cfg.quality_metric_label(),
            cfg.rf,
            cfg.preset_summary(),
            cfg.verify_mode.label(),
            cfg.original_policy.label()
        ));

        std::thread::spawn(move || {
            let cache_root = cache_dir();
            let work_dir = cache_root.join(format!("work_{}", std::process::id()));
            let _ = fs::create_dir_all(&work_dir);
            let log_dir = state_dir().join("logs");
            let _ = fs::create_dir_all(&log_dir);
            let enc_log = log_dir.join(format!(
                "{}_{}.log",
                if cfg.backend == EncodeBackend::HandBrakeCpu {
                    "handbrake"
                } else {
                    "ffmpeg"
                },
                unix_timestamp_now()
            ));

            for (pos, (item_idx, orig_path, rel_path, orig_probe)) in queue.into_iter().enumerate() {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }

                // Guard: refuse if non-target-ext source already has a sibling target file
                let target_out = orig_path.with_extension(cfg.container.extension());
                if target_out != orig_path && target_out.exists() {
                    let reason = format!(
                        "Sibling {} already exists — skipping to avoid overwrite",
                        target_out
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    );
                    let reason_log = reason.clone();
                    let rel_log = rel_path.clone();
                    let _ = handle.update(move |s, tx| {
                        if let Some(it) = s.items.get_mut(item_idx) {
                            it.status = ItemStatus::KeptOriginal { reason };
                        }
                        s.log(format!("[SKIP] {rel_log}: {reason_log}"));
                        tx.instant();
                    });
                    continue;
                }

                let t0 = Instant::now();
                let use_in_place = should_use_in_place(cfg.staging_mode, &orig_path);

                let (encode_in, encode_out, staged_in_cleanup, hb_fs_dir) = if use_in_place {
                    let temp_out = match in_place_temp_path(&orig_path, cfg.container) {
                        Ok(p) => p,
                        Err(err) => {
                            mark_failed(&handle, item_idx, &rel_path, err);
                            continue;
                        }
                    };
                    let _ = fs::remove_file(&temp_out);
                    let parent_dir = orig_path
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| work_dir.clone());
                    let rel_ui = rel_path.clone();
                    let orig_codec_ui = orig_probe.video_codec.clone();
                    let _ = handle.update(move |s, tx| {
                        if let Some(ref mut job) = s.active_job {
                            job.done_count = pos;
                            job.total_count = total;
                            job.current_file = rel_ui.clone();
                        }
                        s.log(format!(
                            "[{}/{total}] In-place direct encode: {} ({}, {}) — skipping staging copy",
                            pos + 1,
                            rel_ui,
                            orig_codec_ui,
                            format_bytes(orig_probe.size_bytes)
                        ));
                        tx.instant();
                    });
                    (orig_path.clone(), temp_out, None, parent_dir)
                } else {
                    let ext = orig_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("mkv");
                    let local_in = work_dir.join(format!("input.{ext}"));
                    let local_out =
                        work_dir.join(format!("output.{}", cfg.container.extension()));
                    let _ = fs::remove_file(&local_in);
                    let _ = fs::remove_file(&local_out);

                    // Phase 1: Stage locally
                    let rel_ui = rel_path.clone();
                    let orig_codec_ui = orig_probe.video_codec.clone();
                    let _ = handle.update(move |s, tx| {
                        if let Some(it) = s.items.get_mut(item_idx) {
                            it.status = ItemStatus::Staging;
                        }
                        if let Some(ref mut job) = s.active_job {
                            job.phase_label = "Staging".into();
                            job.current_file = rel_ui.clone();
                            job.done_count = pos;
                            job.total_count = total;
                            job.file_pct = 0.0;
                            job.detail = format!("Copying locally ({}/{total})", pos + 1);
                        }
                        s.log(format!(
                            "[{}/{total}] Staging {} ({}, {})",
                            pos + 1,
                            rel_ui,
                            orig_codec_ui,
                            format_bytes(orig_probe.size_bytes)
                        ));
                        tx.instant();
                    });

                    if let Err(err) = copy_with_verify(&orig_path, &local_in) {
                        let _ = fs::remove_file(&local_in);
                        mark_failed(&handle, item_idx, &rel_path, err);
                        continue;
                    }

                    if stop_flag.load(Ordering::Relaxed) {
                        let _ = fs::remove_file(&local_in);
                        break;
                    }

                    (local_in.clone(), local_out, Some(local_in), work_dir.clone())
                };

                let cleanup_temps = |staged_in: &Option<PathBuf>, out_path: &Path| {
                    if let Some(p) = staged_in {
                        let _ = fs::remove_file(p);
                    }
                    let _ = fs::remove_file(out_path);
                };

                // Phase 2: Encode via selected backend (HandBrakeCLI or FFmpeg CPU/VAAPI/NVENC GPU)
                let rel_ui = rel_path.clone();
                let encoder_name = cfg.active_encoder_name();
                let encoder_detail = cfg.encoder_detail();
                let _ = handle.update(move |s, tx| {
                    if let Some(it) = s.items.get_mut(item_idx) {
                        it.status = ItemStatus::Encoding {
                            pct_tenths: 0,
                            detail: format!("Starting {encoder_name}..."),
                        };
                    }
                    if let Some(ref mut job) = s.active_job {
                        job.phase_label = if use_in_place {
                            "Encoding (In-Place)".into()
                        } else {
                            "Encoding".into()
                        };
                        job.current_file = rel_ui;
                        job.file_pct = 0.0;
                        job.detail = format!("Encoding {encoder_detail}...");
                    }
                    tx.instant();
                });

                let handle_prog = handle.clone();
                let mut emit_prog = move |prog: crate::media::EncodeProgress| {
                    let pct = prog.pct;
                    let mut parts = vec![format!("{pct:.1}%")];
                    if let Some(fps) = prog.fps {
                        parts.push(format!("{fps:.1} fps"));
                    }
                    if let Some(ref eta) = prog.eta {
                        parts.push(format!("ETA {eta}"));
                    }
                    let detail = parts.join(" · ");
                    let detail_item = detail.clone();
                    let pct_tenths = (pct * 10.0).round() as u16;
                    let _ = handle_prog.update(move |s, tx| {
                        if let Some(it) = s.items.get_mut(item_idx) {
                            it.status = ItemStatus::Encoding {
                                pct_tenths,
                                detail: detail_item,
                            };
                        }
                        if let Some(ref mut job) = s.active_job {
                            job.file_pct = pct;
                            job.detail = detail;
                        }
                        tx.instant();
                    });
                };

                let enc_res = match cfg.backend {
                    EncodeBackend::HandBrakeCpu => match tools.handbrake.as_deref() {
                        Some(hb_cmd) => {
                            let full_cmd = build_handbrake_args(
                                hb_cmd,
                                &encode_in,
                                &encode_out,
                                &hb_fs_dir,
                                &cfg,
                            );
                            run_handbrake_with_progress(
                                &full_cmd,
                                &enc_log,
                                &stop_flag,
                                &active_child,
                                &mut emit_prog,
                            )
                        }
                        None => Err("HandBrakeCLI not available".to_string()),
                    },
                    EncodeBackend::FfmpegCpu
                    | EncodeBackend::FfmpegVaapi
                    | EncodeBackend::FfmpegNvenc => {
                        match tools.ffmpeg.as_deref() {
                            Some(ffmpeg_cmd) => {
                                let full_cmd = build_ffmpeg_args(
                                    ffmpeg_cmd,
                                    &encode_in,
                                    &encode_out,
                                    tools.vaapi_device.as_deref(),
                                    &cfg,
                                    true,
                                );
                                run_ffmpeg_with_progress(
                                    &full_cmd,
                                    orig_probe.duration_secs,
                                    &enc_log,
                                    &stop_flag,
                                    &active_child,
                                    &mut emit_prog,
                                )
                            }
                            None => Err("ffmpeg not available".to_string()),
                        }
                    }
                };

                if stop_flag.load(Ordering::Relaxed) {
                    cleanup_temps(&staged_in_cleanup, &encode_out);
                    let _ = handle.update(move |s, tx| {
                        if let Some(it) = s.items.get_mut(item_idx) {
                            it.status = ItemStatus::Convertible;
                        }
                        tx.instant();
                    });
                    break;
                }

                match enc_res {
                    Ok(0) => {}
                    Ok(code) => {
                        cleanup_temps(&staged_in_cleanup, &encode_out);
                        mark_failed(
                            &handle,
                            item_idx,
                            &rel_path,
                            format!(
                                "{} exited with code {code} (log: {})",
                                cfg.backend.label(),
                                enc_log.display()
                            ),
                        );
                        continue;
                    }
                    Err(err) => {
                        cleanup_temps(&staged_in_cleanup, &encode_out);
                        mark_failed(&handle, item_idx, &rel_path, err);
                        continue;
                    }
                }

                // Phase 3: Verify output BEFORE touching or deleting original!
                let verify_label = cfg.verify_mode.label().to_string();
                let _ = handle.update(move |s, tx| {
                    if let Some(it) = s.items.get_mut(item_idx) {
                        it.status = ItemStatus::Verifying;
                    }
                    if let Some(ref mut job) = s.active_job {
                        job.phase_label = "Verifying".into();
                        job.file_pct = 100.0;
                        job.detail = format!("Running {verify_label}...");
                    }
                    tx.instant();
                });

                let (verdict, out_probe_opt) = verify_output(
                    &tools,
                    &orig_probe,
                    &encode_out,
                    cfg.target_codec,
                    cfg.subtitle_mode,
                    cfg.min_savings_pct,
                    cfg.verify_mode,
                );

                let checks_summary = match verdict {
                    VerifyOutcome::Passed { checks, .. } => checks.join(" · "),
                    VerifyOutcome::SavingsTooSmall { reason, .. } => {
                        cleanup_temps(&staged_in_cleanup, &encode_out);
                        let reason_log = reason.clone();
                        let rel_log = rel_path.clone();
                        let _ = handle.update(move |s, tx| {
                            if let Some(it) = s.items.get_mut(item_idx) {
                                it.status = ItemStatus::KeptOriginal { reason };
                            }
                            s.log(format!("[KEEP ORIG] {rel_log}: {reason_log}"));
                            tx.instant();
                        });
                        continue;
                    }
                    VerifyOutcome::Failed { reason } => {
                        cleanup_temps(&staged_in_cleanup, &encode_out);
                        mark_failed(
                            &handle,
                            item_idx,
                            &rel_path,
                            format!("Verification failed (original kept safe): {reason}"),
                        );
                        continue;
                    }
                };

                let Some(out_probe) = out_probe_opt else {
                    cleanup_temps(&staged_in_cleanup, &encode_out);
                    mark_failed(
                        &handle,
                        item_idx,
                        &rel_path,
                        "Missing verified probe info".into(),
                    );
                    continue;
                };

                // Phase 4: Safe finalize (instant atomic rename if in-place, copy-back + verify if staged)
                let _ = handle.update(move |s, tx| {
                    if let Some(it) = s.items.get_mut(item_idx) {
                        it.status = ItemStatus::Finalizing;
                    }
                    if let Some(ref mut job) = s.active_job {
                        job.phase_label = "Finalizing".into();
                        job.detail = match (use_in_place, cfg.original_policy) {
                            (true, OriginalPolicy::KeepOriginal) => {
                                "Swapping verified output in-place & keeping original...".into()
                            }
                            (true, OriginalPolicy::DeleteAfterVerify) => {
                                "Swapping verified output in-place & deleting original...".into()
                            }
                            (false, OriginalPolicy::KeepOriginal) => {
                                "Copying verified output & keeping original...".into()
                            }
                            (false, OriginalPolicy::DeleteAfterVerify) => {
                                "Copying verified output & deleting verified original...".into()
                            }
                        };
                    }
                    tx.instant();
                });

                let finalize_res = safe_finalize_output(
                    &orig_path,
                    &encode_out,
                    cfg.container,
                    cfg.original_policy,
                );
                cleanup_temps(&staged_in_cleanup, &encode_out);

                let (final_path, original_deleted) = match finalize_res {
                    Ok(pair) => pair,
                    Err(err) => {
                        mark_failed(&handle, item_idx, &rel_path, err);
                        continue;
                    }
                };

                let elapsed_secs = t0.elapsed().as_secs_f64();
                let saved_bytes = orig_probe.size_bytes as i64 - out_probe.size_bytes as i64;
                let savings_pct = if orig_probe.size_bytes > 0 {
                    (saved_bytes as f64 / orig_probe.size_bytes as f64) * 100.0
                } else {
                    0.0
                };
                let savings_pct_tenths = (savings_pct * 10.0).round() as i32;
                let output_name = final_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| rel_path.clone());

                let record = HistoryRecord {
                    timestamp_unix: unix_timestamp_now(),
                    file_name: rel_path.clone(),
                    source_path: orig_path.display().to_string(),
                    output_path: final_path.display().to_string(),
                    orig_codec: orig_probe.video_codec.clone(),
                    target_codec: cfg.target_codec.ffprobe_codec_name().to_string(),
                    orig_bytes: orig_probe.size_bytes,
                    new_bytes: out_probe.size_bytes,
                    saved_bytes,
                    savings_pct,
                    elapsed_secs,
                    verify_summary: checks_summary.clone(),
                    original_deleted,
                    rf: cfg.rf,
                    preset: cfg.preset_summary(),
                };

                let rel_log = rel_path.clone();
                let _ = handle.update(move |s, tx| {
                    if let Some(it) = s.items.get_mut(item_idx) {
                        it.status = ItemStatus::Converted {
                            new_bytes: out_probe.size_bytes,
                            saved_bytes,
                            savings_pct_tenths,
                            verify_summary: checks_summary,
                            original_deleted,
                            output_name,
                        };
                    }
                    s.log(format!(
                        "[OK] {rel_log}: {} -> {} (saved {}, {:.1}%) in {} [{}]",
                        format_bytes(orig_probe.size_bytes),
                        format_bytes(out_probe.size_bytes),
                        format_bytes_signed(saved_bytes),
                        savings_pct,
                        format_duration(elapsed_secs),
                        if original_deleted {
                            "orig deleted"
                        } else {
                            "orig kept"
                        }
                    ));
                    s.session_records.push(record.clone());
                    s.history_records.push(record);
                    let _ = save_history(&s.history_records);
                    tx.instant();
                });
            }

            let _ = fs::remove_dir_all(&work_dir);
            let stopped = stop_flag.load(Ordering::Relaxed);

            let _ = handle.update(move |s, tx| {
                s.active_job = None;
                let sum = s.session_summary();
                let msg = if stopped {
                    format!(
                        "Batch stopped. Converted {} file(s), saved {} ({:.1}%).",
                        sum.converted_count,
                        format_bytes_signed(sum.saved_bytes),
                        sum.savings_pct
                    )
                } else {
                    format!(
                        "Batch complete: {} converted, {} kept orig, {} failed — saved {} ({:.1}%).",
                        sum.converted_count,
                        sum.kept_count,
                        sum.failed_count,
                        format_bytes_signed(sum.saved_bytes),
                        sum.savings_pct
                    )
                };
                s.log(msg.clone());
                s.set_banner(sum.failed_count > 0 && sum.converted_count == 0, msg);
                if sum.converted_count > 0 {
                    s.tab = ActiveTab::Report;
                }
                tx.instant();
            });
        });
    }

    pub fn report_records(&self) -> &[HistoryRecord] {
        if !self.session_records.is_empty() {
            &self.session_records
        } else {
            &self.history_records
        }
    }

    pub fn build_markdown_report(&self) -> String {
        let target = self
            .resolved_root
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| self.target_input.text.clone());
        generate_markdown_report(&target, self.report_records())
    }

    pub fn build_csv_report(&self) -> String {
        generate_csv_report(self.report_records())
    }

    pub fn save_report_to_path(&mut self, path: PathBuf, csv: bool) {
        let body = if csv {
            self.build_csv_report()
        } else {
            self.build_markdown_report()
        };
        match fs::write(&path, body.as_bytes()) {
            Ok(()) => self.set_banner(false, format!("Saved report to {}", path.display())),
            Err(e) => self.set_banner(true, format!("Failed saving report: {e}")),
        }
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
    }
}

fn mark_failed(handle: &AppHandle<AppState>, item_idx: usize, rel_path: &str, reason: String) {
    let reason_log = reason.clone();
    let rel_owned = rel_path.to_string();
    let _ = handle.update(move |s, tx| {
        if let Some(it) = s.items.get_mut(item_idx) {
            it.status = ItemStatus::Failed { reason };
        }
        s.log(format!("[FAIL] {rel_owned}: {reason_log}"));
        tx.instant();
    });
}

fn probe_single_item(
    root: &Path,
    path: PathBuf,
    ffprobe_cmd: &[String],
    min_size_bytes: u64,
    target_codec: TargetCodec,
    force_reencode: bool,
) -> MediaItem {
    let rel_path = path
        .strip_prefix(root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string());

    match ffprobe_file(ffprobe_cmd, &path) {
        Ok(probe) => {
            let (status, selected) = if probe.size_bytes < min_size_bytes {
                (ItemStatus::TooSmall, false)
            } else if target_codec.should_skip_codec(&probe.video_codec) {
                (ItemStatus::AlreadyEfficient, force_reencode)
            } else {
                (ItemStatus::Convertible, true)
            };
            MediaItem {
                path,
                rel_path,
                probe: Some(probe),
                selected,
                status,
            }
        }
        Err(err) => MediaItem {
            path,
            rel_path,
            probe: None,
            selected: false,
            status: ItemStatus::ProbeError(err),
        },
    }
}

fn config_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("ribbonmux");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config").join("ribbonmux")
}

fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

fn settings_write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn load_settings_from_path(path: &Path) -> Option<PersistedSettings> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_settings_to_path(path: &Path, settings: &PersistedSettings) -> Result<(), String> {
    let _guard = settings_write_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating config dir: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("Failed serializing settings: {e}"))?;
    fs::write(&tmp, json.as_bytes()).map_err(|e| format!("Failed writing settings tmp: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("Failed committing settings: {e}"))
}

fn state_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("ribbonmux")
}

fn cache_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".cache").join("ribbonmux")
}

fn history_path() -> PathBuf {
    state_dir().join("history.json")
}

fn load_history() -> Vec<HistoryRecord> {
    let path = history_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_history(records: &[HistoryRecord]) -> Result<(), String> {
    let dir = state_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed creating state dir: {e}"))?;
    let tmp = history_path().with_extension("json.tmp");
    let json = serde_json::to_string_pretty(records)
        .map_err(|e| format!("Failed serializing history: {e}"))?;
    fs::write(&tmp, json.as_bytes()).map_err(|e| format!("Failed writing history tmp: {e}"))?;
    fs::rename(&tmp, history_path()).map_err(|e| format!("Failed committing history: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_settings_round_trip_and_partial_json_defaults() {
        let base = std::env::temp_dir().join(format!(
            "ribbonmux_settings_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let path = base.join("settings.json");

        let mut cfg = ConvertConfig::default();
        cfg.backend = EncodeBackend::FfmpegVaapi;
        cfg.target_codec = TargetCodec::Av1;
        cfg.bit_depth = BitDepth::Bit10;
        cfg.container = ContainerFormat::Mp4;
        cfg.rf = 135.0;
        cfg.preset = EncoderPreset::Slow;
        cfg.original_policy = OriginalPolicy::DeleteAfterVerify;
        cfg.verify_mode = VerifyMode::StandardProbe;
        cfg.audio_mode = AudioMode::Opus128;
        cfg.subtitle_mode = SubtitleMode::Drop;
        cfg.min_savings_pct = 5.0;
        cfg.auto_crop = true;
        cfg.force_reencode = true;
        cfg.extra_encopts = "enable-overlays=1".to_string();

        let saved = PersistedSettings {
            target_dir: "/mnt/nas/Movies".to_string(),
            config: cfg,
            appearance: AppearancePref::Dark,
        };
        save_settings_to_path(&path, &saved).expect("save settings");

        let loaded = load_settings_from_path(&path).expect("load settings");
        assert_eq!(loaded.target_dir, "/mnt/nas/Movies");
        assert_eq!(loaded.appearance, AppearancePref::Dark);
        assert_eq!(loaded.config.backend, EncodeBackend::FfmpegVaapi);
        assert_eq!(loaded.config.target_codec, TargetCodec::Av1);
        assert_eq!(loaded.config.bit_depth, BitDepth::Bit10);
        assert_eq!(loaded.config.container, ContainerFormat::Mp4);
        assert!((loaded.config.rf - 135.0).abs() < 0.01);
        assert_eq!(loaded.config.preset, EncoderPreset::Slow);
        assert_eq!(loaded.config.original_policy, OriginalPolicy::DeleteAfterVerify);
        assert_eq!(loaded.config.verify_mode, VerifyMode::StandardProbe);
        assert_eq!(loaded.config.audio_mode, AudioMode::Opus128);
        assert_eq!(loaded.config.subtitle_mode, SubtitleMode::Drop);
        assert_eq!(loaded.config.extra_encopts, "enable-overlays=1");
        assert!(loaded.config.auto_crop);
        assert!(loaded.config.force_reencode);

        // Partial/legacy JSON missing newer fields must still deserialize cleanly with defaults
        let partial_path = base.join("partial.json");
        fs::write(
            &partial_path,
            r#"{"target_dir": "/media/Shows", "config": {"target_codec": "Av1"}}"#,
        )
        .unwrap();
        let partial = load_settings_from_path(&partial_path).expect("load partial");
        assert_eq!(partial.target_dir, "/media/Shows");
        assert_eq!(partial.config.target_codec, TargetCodec::Av1);
        assert_eq!(partial.config.backend, EncodeBackend::HandBrakeCpu);
        assert_eq!(partial.appearance, AppearancePref::System);

        let _ = fs::remove_dir_all(&base);
    }
}
