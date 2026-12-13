//! Media discovery, `ffprobe` inspection, HandBrakeCLI execution, post-encode verification,
//! atomic file finalization, and Markdown/CSV savings report generation.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "ts", "m2ts", "mts", "mpg", "mpeg", "flv", "webm",
    "ogm", "divx", "vob",
];

pub const SKIP_DIR_NAMES: &[&str] = &[
    "#recycle",
    "@eaDir",
    "$RECYCLE.BIN",
    "System Volume Information",
    ".Trash-1000",
];

pub const AUDIO_COPY_MASK: &str =
    "aac,ac3,eac3,truehd,dts,dtshd,mp2,mp3,opus,vorbis,flac,alac,pcm";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StagingMode {
    #[default]
    Auto,
    InPlace,
    LocalCache,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountInfo {
    pub fstype: String,
    pub is_local: bool,
}

pub fn parse_mount_info_from_proc_mounts(proc_mounts: &str, target: &Path) -> MountInfo {
    let target_str = target.to_string_lossy();
    let mut best_len = 0usize;
    let mut best_fs = String::from("local");

    for line in proc_mounts.lines() {
        let mut cols = line.split_whitespace();
        let (Some(_src), Some(mnt_raw), Some(fstype)) = (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if fstype == "autofs" {
            continue;
        }
        let mnt = mnt_raw.replace("\\040", " ");
        let matches = if mnt == "/" {
            target_str.starts_with('/')
        } else {
            target_str == mnt
                || (target_str.starts_with(&mnt)
                    && target_str.as_bytes().get(mnt.len()) == Some(&b'/'))
        };
        if matches && mnt.len() >= best_len {
            best_len = mnt.len();
            best_fs = fstype.to_string();
        }
    }

    let lower = best_fs.to_ascii_lowercase();
    let is_network = matches!(
        lower.as_str(),
        "cifs"
            | "smb3"
            | "smbfs"
            | "nfs"
            | "nfs4"
            | "fuse.gvfsd-fuse"
            | "fuse.kio-fuse"
            | "fuse.sshfs"
            | "fuse.rclone"
            | "davfs"
    );

    MountInfo {
        fstype: best_fs,
        is_local: !is_network,
    }
}

pub fn detect_mount_info(path: &Path) -> MountInfo {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        parse_mount_info_from_proc_mounts(&mounts, &resolved)
    } else {
        MountInfo {
            fstype: "local".to_string(),
            is_local: true,
        }
    }
}

pub fn should_use_in_place(mode: StagingMode, path: &Path) -> bool {
    match mode {
        StagingMode::InPlace => true,
        StagingMode::LocalCache => false,
        StagingMode::Auto => detect_mount_info(path).is_local,
    }
}

pub fn in_place_temp_path(
    orig_path: &Path,
    container: ContainerFormat,
) -> Result<PathBuf, String> {
    let parent = orig_path
        .parent()
        .ok_or_else(|| format!("Original file has no parent dir: {}", orig_path.display()))?;
    let target_path = orig_path.with_extension(container.extension());
    let target_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Invalid target filename".to_string())?;
    Ok(parent.join(format!(".hevc_tmp_{target_name}")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OriginalPolicy {
    #[default]
    KeepOriginal,
    DeleteAfterVerify,
}

impl OriginalPolicy {
    pub fn label(self) -> &'static str {
        match self {
            Self::KeepOriginal => "Keep Original",
            Self::DeleteAfterVerify => "Delete After Verify",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VerifyMode {
    #[default]
    StandardProbe,
    DeepDecode,
}

impl VerifyMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::StandardProbe => "ffprobe Integrity",
            Self::DeepDecode => "Deep Decode (ffprobe + ffmpeg)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EncodeBackend {
    #[default]
    HandBrakeCpu,
    FfmpegCpu,
    FfmpegVaapi,
    FfmpegNvenc,
}

impl EncodeBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::HandBrakeCpu => "HB",
            Self::FfmpegCpu => "CPU",
            Self::FfmpegVaapi => "VAAPI",
            Self::FfmpegNvenc => "NVENC",
        }
    }

    pub fn long_label(self) -> &'static str {
        match self {
            Self::HandBrakeCpu => "HandBrake (CPU)",
            Self::FfmpegCpu => "FFmpeg (CPU)",
            Self::FfmpegVaapi => "AMD/Intel (VAAPI)",
            Self::FfmpegNvenc => "NVIDIA (NVENC)",
        }
    }

    pub fn is_gpu(self) -> bool {
        matches!(self, Self::FfmpegVaapi | Self::FfmpegNvenc)
    }

    pub fn has_speed_presets(self) -> bool {
        !matches!(self, Self::FfmpegVaapi)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BitDepth {
    Bit8,
    #[default]
    Bit10,
}

impl BitDepth {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bit8 => "8-bit",
            Self::Bit10 => "10-bit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ContainerFormat {
    #[default]
    Mkv,
    Mp4,
    Webm,
}

impl ContainerFormat {
    pub fn cli_format(self) -> &'static str {
        match self {
            Self::Mkv => "av_mkv",
            Self::Mp4 => "av_mp4",
            Self::Webm => "av_webm",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mkv => "MKV",
            Self::Mp4 => "MP4",
            Self::Webm => "WebM",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MaxResolution {
    #[default]
    Source,
    Uhd4k,
    Fhd1080,
    Hd720,
    Sd480,
}

impl MaxResolution {
    pub const ALL: [Self; 5] = [
        Self::Source,
        Self::Uhd4k,
        Self::Fhd1080,
        Self::Hd720,
        Self::Sd480,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::Uhd4k => "4K (2160p)",
            Self::Fhd1080 => "1080p",
            Self::Hd720 => "720p",
            Self::Sd480 => "480p",
        }
    }

    pub fn bounds(self) -> Option<(u32, u32)> {
        match self {
            Self::Source => None,
            Self::Uhd4k => Some((3840, 2160)),
            Self::Fhd1080 => Some((1920, 1080)),
            Self::Hd720 => Some((1280, 720)),
            Self::Sd480 => Some((854, 480)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FrameRateCap {
    #[default]
    Source,
    Fps60,
    Fps30,
    Fps24,
}

impl FrameRateCap {
    pub const ALL: [Self; 4] = [Self::Source, Self::Fps60, Self::Fps30, Self::Fps24];

    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "Same as Source",
            Self::Fps60 => "60 fps",
            Self::Fps30 => "30 fps",
            Self::Fps24 => "24 fps",
        }
    }

    pub fn max_fps(self) -> Option<&'static str> {
        match self {
            Self::Source => None,
            Self::Fps60 => Some("60"),
            Self::Fps30 => Some("30"),
            Self::Fps24 => Some("23.976"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ProResProfile {
    Proxy,
    Lt,
    #[default]
    Standard,
    Hq,
    ProRes4444,
}

impl ProResProfile {
    pub const ALL: [Self; 5] = [
        Self::Proxy,
        Self::Lt,
        Self::Standard,
        Self::Hq,
        Self::ProRes4444,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Proxy => "Proxy",
            Self::Lt => "LT",
            Self::Standard => "Standard",
            Self::Hq => "HQ",
            Self::ProRes4444 => "4444",
        }
    }

    pub fn cli_value(self) -> &'static str {
        match self {
            Self::Proxy => "proxy",
            Self::Lt => "lt",
            Self::Standard => "standard",
            Self::Hq => "hq",
            Self::ProRes4444 => "4444",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QualityPreset {
    ArchivalMaster,
    GeneralLibrary,
    StreamingMobile,
}

impl QualityPreset {
    pub const ALL: [Self; 3] = [
        Self::ArchivalMaster,
        Self::GeneralLibrary,
        Self::StreamingMobile,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::ArchivalMaster => "Archival / Master",
            Self::GeneralLibrary => "General / Library",
            Self::StreamingMobile => "Streaming / Mobile",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::ArchivalMaster => "Archival",
            Self::GeneralLibrary => "General",
            Self::StreamingMobile => "Streaming",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::ArchivalMaster => "CRF 19 · Slow · 10-bit · MKV",
            Self::GeneralLibrary => "CRF 22 · Slow · 10-bit · MKV",
            Self::StreamingMobile => "CRF 27 · Med · 8-bit Main · MP4",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ArchivalMaster => "Near-transparent master quality (CRF 18–20, slow, 10-bit).",
            Self::GeneralLibrary => "Balanced personal media library (CRF 22–24, slow, 10-bit).",
            Self::StreamingMobile => "Max compatibility & small size (CRF 26–28, medium, 8-bit Main).",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EncoderTune {
    #[default]
    None,
    Film,
    Animation,
    Grain,
    FastDecode,
    Ssim,
    Vq,
    MsSsim,
}

impl EncoderTune {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Default",
            Self::Film => "Film",
            Self::Animation => "Animation",
            Self::Grain => "Grain",
            Self::FastDecode => "Fast Decode",
            Self::Ssim => "SSIM",
            Self::Vq => "VQ",
            Self::MsSsim => "MS-SSIM",
        }
    }

    pub fn cli_value(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Film => Some("film"),
            Self::Animation => Some("animation"),
            Self::Grain => Some("grain"),
            Self::FastDecode => Some("fastdecode"),
            Self::Ssim => Some("ssim"),
            Self::Vq => Some("vq"),
            Self::MsSsim => Some("ms-ssim"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EncoderProfile {
    #[default]
    Auto,
    Main,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AudioMode {
    #[default]
    CopyAll,
    Aac192,
    Aac128,
    Opus128,
}

impl AudioMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::CopyAll => "Copy All",
            Self::Aac192 => "AAC 192k",
            Self::Aac128 => "AAC 128k",
            Self::Opus128 => "Opus 128k",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SubtitleMode {
    #[default]
    CopyAll,
    Drop,
}

impl SubtitleMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::CopyAll => "Copy All (Soft)",
            Self::Drop => "Drop Subtitles",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TargetCodec {
    H264,
    #[default]
    Hevc,
    Av1,
    Vp9,
    ProRes,
}

impl TargetCodec {
    pub const ALL: [Self; 5] = [Self::H264, Self::Hevc, Self::Av1, Self::Vp9, Self::ProRes];

    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
            Self::Vp9 => "VP9",
            Self::ProRes => "ProRes",
        }
    }

    pub fn default_bit_depth(self) -> BitDepth {
        match self {
            Self::H264 => BitDepth::Bit8,
            Self::Hevc | Self::Av1 | Self::Vp9 | Self::ProRes => BitDepth::Bit10,
        }
    }

    pub fn encoder_detail_for(self, depth: BitDepth) -> &'static str {
        match (self, depth) {
            (Self::H264, BitDepth::Bit8) => "x264 8-bit",
            (Self::H264, BitDepth::Bit10) => "x264 10-bit",
            (Self::Hevc, BitDepth::Bit8) => "x265 8-bit",
            (Self::Hevc, BitDepth::Bit10) => "x265 10-bit",
            (Self::Av1, BitDepth::Bit8) => "SVT-AV1 8-bit",
            (Self::Av1, BitDepth::Bit10) => "SVT-AV1 10-bit",
            (Self::Vp9, BitDepth::Bit8) => "VP9 8-bit",
            (Self::Vp9, BitDepth::Bit10) => "VP9 10-bit",
            (Self::ProRes, _) => "ProRes 10-bit 4:2:2",
        }
    }

    pub fn handbrake_encoder_for(self, depth: BitDepth) -> &'static str {
        match (self, depth) {
            (Self::H264, BitDepth::Bit8) => "x264",
            (Self::H264, BitDepth::Bit10) => "x264_10bit",
            (Self::Hevc, BitDepth::Bit8) => "x265",
            (Self::Hevc, BitDepth::Bit10) => "x265_10bit",
            (Self::Av1, BitDepth::Bit8) => "svt_av1",
            (Self::Av1, BitDepth::Bit10) => "svt_av1_10bit",
            (Self::Vp9, BitDepth::Bit8) => "VP9",
            (Self::Vp9, BitDepth::Bit10) => "VP9_10bit",
            (Self::ProRes, _) => "ff_prores",
        }
    }

    pub fn ffprobe_codec_name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
            Self::Vp9 => "vp9",
            Self::ProRes => "prores",
        }
    }

    pub fn default_rf(self) -> f32 {
        match self {
            Self::H264 => 20.0,
            Self::Hevc => 22.0,
            Self::Av1 => 28.0,
            Self::Vp9 => 30.0,
            Self::ProRes => 20.0,
        }
    }

    pub fn rf_choices(self) -> [f32; 4] {
        match self {
            Self::H264 | Self::Hevc => [18.0, 20.0, 22.0, 26.0],
            Self::Av1 | Self::Vp9 => [24.0, 28.0, 32.0, 36.0],
            Self::ProRes => [18.0, 20.0, 22.0, 24.0],
        }
    }

    pub fn rf_slider_range(self) -> std::ops::RangeInclusive<f32> {
        match self {
            Self::H264 | Self::Hevc => 14.0..=32.0,
            Self::Av1 | Self::Vp9 => 18.0..=45.0,
            Self::ProRes => 14.0..=30.0,
        }
    }

    pub fn preset_cli_value(self, preset: EncoderPreset) -> &'static str {
        match self {
            Self::H264 | Self::Hevc | Self::Vp9 => match preset {
                EncoderPreset::VeryFast => "veryfast",
                EncoderPreset::Faster => "faster",
                EncoderPreset::Fast => "fast",
                EncoderPreset::Medium => "medium",
                EncoderPreset::Slow => "slow",
                EncoderPreset::Slower => "slower",
            },
            Self::Av1 => match preset {
                EncoderPreset::VeryFast => "10",
                EncoderPreset::Faster => "8",
                EncoderPreset::Fast => "7",
                EncoderPreset::Medium => "6",
                EncoderPreset::Slow => "4",
                EncoderPreset::Slower => "3",
            },
            Self::ProRes => "auto",
        }
    }

    pub fn vp9_cpu_used(preset: EncoderPreset) -> &'static str {
        match preset {
            EncoderPreset::VeryFast => "5",
            EncoderPreset::Faster => "4",
            EncoderPreset::Fast => "3",
            EncoderPreset::Medium => "2",
            EncoderPreset::Slow => "1",
            EncoderPreset::Slower => "0",
        }
    }

    pub fn quick_preset_labels(self) -> [&'static str; 3] {
        match self {
            Self::H264 | Self::Hevc | Self::Vp9 => ["Fast", "Medium", "Slow"],
            Self::Av1 => ["Fast (7)", "Med (6)", "Slow (4)"],
            Self::ProRes => ["Fast", "Standard", "HQ"],
        }
    }

    pub fn full_preset_labels(self) -> [&'static str; 6] {
        match self {
            Self::H264 | Self::Hevc | Self::Vp9 => {
                ["VeryFast", "Faster", "Fast", "Medium", "Slow", "Slower"]
            }
            Self::Av1 => ["10 (Fastest)", "8", "7", "6 (Bal)", "4 (Arch)", "3 (Slow)"],
            Self::ProRes => ["Auto", "Auto", "Auto", "Auto", "Auto", "Auto"],
        }
    }

    pub fn tune_options(self) -> &'static [EncoderTune] {
        match self {
            Self::H264 => &[
                EncoderTune::None,
                EncoderTune::Film,
                EncoderTune::Animation,
                EncoderTune::Grain,
                EncoderTune::FastDecode,
            ],
            Self::Hevc => &[
                EncoderTune::None,
                EncoderTune::Animation,
                EncoderTune::Grain,
                EncoderTune::FastDecode,
                EncoderTune::Ssim,
            ],
            Self::Av1 => &[
                EncoderTune::None,
                EncoderTune::Vq,
                EncoderTune::Ssim,
                EncoderTune::MsSsim,
                EncoderTune::FastDecode,
            ],
            Self::Vp9 | Self::ProRes => &[EncoderTune::None],
        }
    }

    pub fn profile_options(self, depth: BitDepth) -> &'static [(EncoderProfile, &'static str)] {
        match (self, depth) {
            (Self::H264, BitDepth::Bit8) => &[
                (EncoderProfile::Auto, "Auto"),
                (EncoderProfile::Main, "Main"),
                (EncoderProfile::High, "High"),
            ],
            (Self::H264, BitDepth::Bit10) => &[
                (EncoderProfile::Auto, "Auto"),
                (EncoderProfile::High, "High10"),
            ],
            (Self::Hevc, BitDepth::Bit8) => &[
                (EncoderProfile::Auto, "Auto"),
                (EncoderProfile::Main, "Main"),
            ],
            (Self::Hevc, BitDepth::Bit10) => &[
                (EncoderProfile::Auto, "Auto"),
                (EncoderProfile::Main, "Main10"),
            ],
            (Self::Av1, _) => &[
                (EncoderProfile::Auto, "Auto"),
                (EncoderProfile::Main, "Main"),
            ],
            (Self::Vp9 | Self::ProRes, _) => &[(EncoderProfile::Auto, "Auto")],
        }
    }

    pub fn profile_cli_value(self, depth: BitDepth, profile: EncoderProfile) -> Option<&'static str> {
        match (self, depth, profile) {
            (_, _, EncoderProfile::Auto) => None,
            (Self::H264, BitDepth::Bit8, EncoderProfile::Main) => Some("main"),
            (Self::H264, BitDepth::Bit8, EncoderProfile::High) => Some("high"),
            (Self::H264, BitDepth::Bit10, EncoderProfile::High | EncoderProfile::Main) => {
                Some("high10")
            }
            (Self::Hevc, BitDepth::Bit8, EncoderProfile::Main | EncoderProfile::High) => {
                Some("main")
            }
            (Self::Hevc, BitDepth::Bit10, EncoderProfile::Main | EncoderProfile::High) => {
                Some("main10")
            }
            (Self::Av1, _, EncoderProfile::Main | EncoderProfile::High) => Some("main"),
            (Self::Vp9 | Self::ProRes, _, _) => None,
        }
    }

    pub fn supports_hdr_metadata(self, depth: BitDepth) -> bool {
        depth == BitDepth::Bit10 && matches!(self, Self::Hevc | Self::Av1)
    }

    pub fn should_skip_codec(self, codec: &str) -> bool {
        let lower = codec.to_ascii_lowercase();
        match self {
            Self::H264 => matches!(lower.as_str(), "h264" | "avc"),
            Self::Hevc => matches!(lower.as_str(), "hevc" | "h265" | "av1" | "vp9"),
            Self::Av1 => matches!(lower.as_str(), "av1"),
            Self::Vp9 => matches!(lower.as_str(), "vp9" | "av1"),
            Self::ProRes => matches!(lower.as_str(), "prores"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EncoderPreset {
    VeryFast,
    Faster,
    Fast,
    #[default]
    Medium,
    Slow,
    Slower,
}

impl EncoderPreset {
    pub const ALL: [Self; 6] = [
        Self::VeryFast,
        Self::Faster,
        Self::Fast,
        Self::Medium,
        Self::Slow,
        Self::Slower,
    ];
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ConvertConfig {
    #[serde(default)]
    pub backend: EncodeBackend,
    #[serde(default)]
    pub target_codec: TargetCodec,
    #[serde(default)]
    pub bit_depth: BitDepth,
    #[serde(default)]
    pub container: ContainerFormat,
    pub rf: f32,
    pub preset: EncoderPreset,
    #[serde(default)]
    pub tune: EncoderTune,
    #[serde(default)]
    pub profile: EncoderProfile,
    #[serde(default)]
    pub prores_profile: ProResProfile,
    #[serde(default)]
    pub max_resolution: MaxResolution,
    #[serde(default)]
    pub frame_rate_cap: FrameRateCap,
    #[serde(default)]
    pub av1_film_grain: u8,
    #[serde(default)]
    pub audio_mode: AudioMode,
    #[serde(default)]
    pub subtitle_mode: SubtitleMode,
    #[serde(default = "default_true")]
    pub decomb: bool,
    #[serde(default = "default_true")]
    pub preserve_hdr: bool,
    #[serde(default)]
    pub extra_encopts: String,
    #[serde(default)]
    pub staging_mode: StagingMode,
    pub original_policy: OriginalPolicy,
    pub verify_mode: VerifyMode,
    pub min_savings_pct: f32,
    pub min_size_mb: f64,
    pub auto_crop: bool,
    pub force_reencode: bool,
}

impl Default for ConvertConfig {
    fn default() -> Self {
        Self {
            backend: EncodeBackend::HandBrakeCpu,
            target_codec: TargetCodec::Hevc,
            bit_depth: TargetCodec::Hevc.default_bit_depth(),
            container: ContainerFormat::Mkv,
            rf: TargetCodec::Hevc.default_rf(),
            preset: EncoderPreset::Slow,
            tune: EncoderTune::None,
            profile: EncoderProfile::Auto,
            prores_profile: ProResProfile::Standard,
            max_resolution: MaxResolution::Source,
            frame_rate_cap: FrameRateCap::Source,
            av1_film_grain: 0,
            audio_mode: AudioMode::CopyAll,
            subtitle_mode: SubtitleMode::CopyAll,
            decomb: true,
            preserve_hdr: true,
            extra_encopts: String::new(),
            staging_mode: StagingMode::Auto,
            original_policy: OriginalPolicy::KeepOriginal,
            verify_mode: VerifyMode::DeepDecode,
            min_savings_pct: 10.0,
            min_size_mb: 10.0,
            auto_crop: false,
            force_reencode: false,
        }
    }
}

impl ConvertConfig {
    pub fn apply_quality_preset(&mut self, preset: QualityPreset) {
        let codec = self.target_codec;
        let backend = self.backend;
        match preset {
            QualityPreset::ArchivalMaster => {
                self.bit_depth = BitDepth::Bit10;
                self.container = ContainerFormat::Mkv;
                self.preset = EncoderPreset::Slow;
                self.profile = EncoderProfile::Auto;
                self.prores_profile = ProResProfile::Hq;
                self.audio_mode = AudioMode::CopyAll;
                self.subtitle_mode = SubtitleMode::CopyAll;
                self.preserve_hdr = true;
                self.rf = match (backend, codec) {
                    (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => 100.0,
                    (EncodeBackend::FfmpegVaapi, _) => 20.0,
                    (EncodeBackend::FfmpegNvenc, TargetCodec::Av1) => 24.0,
                    (EncodeBackend::FfmpegNvenc, _) => 20.0,
                    (_, TargetCodec::Av1 | TargetCodec::Vp9) => 24.0,
                    (_, _) => 19.0,
                };
            }
            QualityPreset::GeneralLibrary => {
                self.bit_depth = BitDepth::Bit10;
                self.container = ContainerFormat::Mkv;
                self.preset = EncoderPreset::Slow;
                self.profile = EncoderProfile::Auto;
                self.prores_profile = ProResProfile::Standard;
                self.audio_mode = AudioMode::CopyAll;
                self.subtitle_mode = SubtitleMode::CopyAll;
                self.preserve_hdr = true;
                self.rf = match (backend, codec) {
                    (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => 130.0,
                    (EncodeBackend::FfmpegVaapi, _) => 26.0,
                    (EncodeBackend::FfmpegNvenc, TargetCodec::Av1) => 30.0,
                    (EncodeBackend::FfmpegNvenc, _) => 26.0,
                    (_, TargetCodec::Av1) => 28.0,
                    (_, TargetCodec::Vp9) => 30.0,
                    (_, _) => 22.0,
                };
            }
            QualityPreset::StreamingMobile => {
                self.bit_depth = BitDepth::Bit8;
                self.container = if codec == TargetCodec::Vp9 {
                    ContainerFormat::Webm
                } else {
                    ContainerFormat::Mp4
                };
                self.preset = EncoderPreset::Medium;
                self.profile = EncoderProfile::Main;
                self.prores_profile = ProResProfile::Proxy;
                self.audio_mode = if self.container == ContainerFormat::Webm {
                    AudioMode::Opus128
                } else {
                    AudioMode::Aac128
                };
                self.preserve_hdr = false;
                self.rf = match (backend, codec) {
                    (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => 155.0,
                    (EncodeBackend::FfmpegVaapi, _) => 30.0,
                    (EncodeBackend::FfmpegNvenc, TargetCodec::Av1) => 34.0,
                    (EncodeBackend::FfmpegNvenc, _) => 30.0,
                    (_, TargetCodec::Av1 | TargetCodec::Vp9) => 34.0,
                    (_, _) => 27.0,
                };
            }
        }
        if backend.is_gpu() && codec == TargetCodec::H264 {
            self.bit_depth = BitDepth::Bit8;
        }
    }

    pub fn active_quality_preset(&self) -> Option<QualityPreset> {
        let is_archival_rf = match (self.backend, self.target_codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => self.rf <= 115.0,
            (_, TargetCodec::Av1 | TargetCodec::Vp9) => self.rf <= 26.0,
            _ => (18.0..=20.5).contains(&self.rf),
        };
        let is_general_rf = match (self.backend, self.target_codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => (120.0..=145.0).contains(&self.rf),
            (EncodeBackend::FfmpegVaapi | EncodeBackend::FfmpegNvenc, _) => {
                (24.0..=27.5).contains(&self.rf)
            }
            (_, TargetCodec::Av1 | TargetCodec::Vp9) => (27.0..=31.0).contains(&self.rf),
            _ => (21.5..=24.5).contains(&self.rf),
        };
        let is_streaming_rf = match (self.backend, self.target_codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => self.rf >= 150.0,
            (EncodeBackend::FfmpegVaapi | EncodeBackend::FfmpegNvenc, _) => self.rf >= 28.0,
            (_, TargetCodec::Av1 | TargetCodec::Vp9) => self.rf >= 32.0,
            _ => (25.5..=29.0).contains(&self.rf),
        };

        if self.bit_depth == BitDepth::Bit10
            && matches!(self.preset, EncoderPreset::Slow | EncoderPreset::Slower)
            && is_archival_rf
            && self.container == ContainerFormat::Mkv
        {
            return Some(QualityPreset::ArchivalMaster);
        }
        if self.bit_depth == BitDepth::Bit10
            && matches!(self.preset, EncoderPreset::Slow | EncoderPreset::Medium)
            && is_general_rf
            && self.container == ContainerFormat::Mkv
        {
            return Some(QualityPreset::GeneralLibrary);
        }
        if self.effective_bit_depth() == BitDepth::Bit8
            && matches!(self.preset, EncoderPreset::Medium | EncoderPreset::Fast)
            && is_streaming_rf
        {
            return Some(QualityPreset::StreamingMobile);
        }
        None
    }

    pub fn effective_bit_depth(&self) -> BitDepth {
        // Hardware H.264 (both AMD VAAPI and NVIDIA NVENC) is 8-bit only;
        // ProRes is always 10-bit; HEVC & AV1 hardware encoders support both 8-bit and 10-bit.
        if self.target_codec == TargetCodec::ProRes {
            BitDepth::Bit10
        } else if self.backend.is_gpu() && self.target_codec == TargetCodec::H264 {
            BitDepth::Bit8
        } else {
            self.bit_depth
        }
    }

    pub fn encoder_detail(&self) -> &'static str {
        let depth = self.effective_bit_depth();
        match self.backend {
            EncodeBackend::HandBrakeCpu => self.target_codec.encoder_detail_for(depth),
            EncodeBackend::FfmpegCpu => match (self.target_codec, depth) {
                (TargetCodec::H264, BitDepth::Bit8) => "libx264 8-bit",
                (TargetCodec::H264, BitDepth::Bit10) => "libx264 10-bit",
                (TargetCodec::Hevc, BitDepth::Bit8) => "libx265 8-bit",
                (TargetCodec::Hevc, BitDepth::Bit10) => "libx265 10-bit",
                (TargetCodec::Av1, BitDepth::Bit8) => "libsvtav1 8-bit",
                (TargetCodec::Av1, BitDepth::Bit10) => "libsvtav1 10-bit",
                (TargetCodec::Vp9, BitDepth::Bit8) => "libvpx-vp9 8-bit",
                (TargetCodec::Vp9, BitDepth::Bit10) => "libvpx-vp9 10-bit",
                (TargetCodec::ProRes, _) => "prores_ks 10-bit",
            },
            EncodeBackend::FfmpegVaapi => match (self.target_codec, depth) {
                (TargetCodec::H264, _) => "h264_vaapi 8-bit GPU",
                (TargetCodec::Hevc, BitDepth::Bit8) => "hevc_vaapi 8-bit GPU",
                (TargetCodec::Hevc, BitDepth::Bit10) => "hevc_vaapi 10-bit GPU",
                (TargetCodec::Av1, BitDepth::Bit8) => "av1_vaapi 8-bit GPU",
                (TargetCodec::Av1, BitDepth::Bit10) => "av1_vaapi 10-bit GPU",
                (TargetCodec::Vp9, _) => "vp9_vaapi GPU",
                (TargetCodec::ProRes, _) => "prores_ks 10-bit CPU",
            },
            EncodeBackend::FfmpegNvenc => match (self.target_codec, depth) {
                (TargetCodec::H264, _) => "h264_nvenc 8-bit GPU",
                (TargetCodec::Hevc, BitDepth::Bit8) => "hevc_nvenc 8-bit GPU",
                (TargetCodec::Hevc, BitDepth::Bit10) => "hevc_nvenc 10-bit GPU",
                (TargetCodec::Av1, BitDepth::Bit8) => "av1_nvenc 8-bit GPU",
                (TargetCodec::Av1, BitDepth::Bit10) => "av1_nvenc 10-bit GPU",
                (TargetCodec::Vp9, _) => "libvpx-vp9 CPU",
                (TargetCodec::ProRes, _) => "prores_ks 10-bit CPU",
            },
        }
    }

    pub fn handbrake_encoder(&self) -> &'static str {
        self.target_codec.handbrake_encoder_for(self.bit_depth)
    }

    pub fn ffmpeg_encoder(&self) -> &'static str {
        match (self.backend, self.target_codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::H264) => "h264_vaapi",
            (EncodeBackend::FfmpegVaapi, TargetCodec::Hevc) => "hevc_vaapi",
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => "av1_vaapi",
            (EncodeBackend::FfmpegVaapi, TargetCodec::Vp9) => "vp9_vaapi",
            (EncodeBackend::FfmpegNvenc, TargetCodec::H264) => "h264_nvenc",
            (EncodeBackend::FfmpegNvenc, TargetCodec::Hevc) => "hevc_nvenc",
            (EncodeBackend::FfmpegNvenc, TargetCodec::Av1) => "av1_nvenc",
            (_, TargetCodec::H264) => "libx264",
            (_, TargetCodec::Hevc) => "libx265",
            (_, TargetCodec::Av1) => "libsvtav1",
            (_, TargetCodec::Vp9) => "libvpx-vp9",
            (_, TargetCodec::ProRes) => "prores_ks",
        }
    }

    pub fn active_encoder_name(&self) -> &'static str {
        match self.backend {
            EncodeBackend::HandBrakeCpu => self.handbrake_encoder(),
            EncodeBackend::FfmpegCpu
            | EncodeBackend::FfmpegVaapi
            | EncodeBackend::FfmpegNvenc => self.ffmpeg_encoder(),
        }
    }

    pub fn quality_metric_label(&self) -> &'static str {
        match (self.backend, self.target_codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => "GQ",
            (EncodeBackend::FfmpegVaapi, _) => "QP",
            (EncodeBackend::FfmpegNvenc, _) => "CQ",
            (EncodeBackend::FfmpegCpu, _) => "CRF",
            (EncodeBackend::HandBrakeCpu, _) => "RF",
        }
    }

    pub fn default_quality_for(backend: EncodeBackend, codec: TargetCodec) -> f32 {
        match (backend, codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::H264) => 24.0,
            (EncodeBackend::FfmpegVaapi, TargetCodec::Hevc) => 26.0,
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => 130.0,
            (EncodeBackend::FfmpegNvenc, TargetCodec::H264) => 24.0,
            (EncodeBackend::FfmpegNvenc, TargetCodec::Hevc) => 26.0,
            (EncodeBackend::FfmpegNvenc, TargetCodec::Av1) => 30.0,
            (_, c) => c.default_rf(),
        }
    }

    pub fn quality_choices(&self) -> [f32; 4] {
        match (self.backend, self.target_codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::H264 | TargetCodec::Hevc) => {
                [20.0, 24.0, 28.0, 32.0]
            }
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => [100.0, 130.0, 150.0, 175.0],
            (EncodeBackend::FfmpegNvenc, TargetCodec::H264 | TargetCodec::Hevc) => {
                [20.0, 24.0, 26.0, 30.0]
            }
            (EncodeBackend::FfmpegNvenc, TargetCodec::Av1) => [24.0, 30.0, 34.0, 38.0],
            (_, c) => c.rf_choices(),
        }
    }

    pub fn quality_slider_range(&self) -> std::ops::RangeInclusive<f32> {
        match (self.backend, self.target_codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::H264 | TargetCodec::Hevc) => 16.0..=38.0,
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => 60.0..=200.0,
            (EncodeBackend::FfmpegNvenc, TargetCodec::H264 | TargetCodec::Hevc) => 16.0..=36.0,
            (EncodeBackend::FfmpegNvenc, TargetCodec::Av1) => 20.0..=44.0,
            (_, c) => c.rf_slider_range(),
        }
    }

    pub fn quality_slider_step(&self) -> f32 {
        match (self.backend, self.target_codec) {
            (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => 5.0,
            (EncodeBackend::FfmpegVaapi | EncodeBackend::FfmpegNvenc, _) => 1.0,
            _ => 0.5,
        }
    }

    pub fn nvenc_preset_cli(preset: EncoderPreset) -> &'static str {
        match preset {
            EncoderPreset::VeryFast => "p1",
            EncoderPreset::Faster => "p2",
            EncoderPreset::Fast => "p4",
            EncoderPreset::Medium => "p5",
            EncoderPreset::Slow => "p6",
            EncoderPreset::Slower => "p7",
        }
    }

    pub fn quick_preset_labels(&self) -> [&'static str; 3] {
        match self.backend {
            EncodeBackend::FfmpegNvenc => ["Fast (p4)", "Med (p5)", "Best (p7)"],
            _ => self.target_codec.quick_preset_labels(),
        }
    }

    pub fn full_preset_labels(&self) -> [&'static str; 6] {
        match self.backend {
            EncodeBackend::FfmpegNvenc => [
                "p1 (Fastest)",
                "p2 (Faster)",
                "p4 (Fast)",
                "p5 (Med)",
                "p6 (Slow)",
                "p7 (Best)",
            ],
            _ => self.target_codec.full_preset_labels(),
        }
    }

    pub fn preset_summary(&self) -> String {
        match self.backend {
            EncodeBackend::FfmpegVaapi => "vaapi-hw".to_string(),
            EncodeBackend::FfmpegNvenc => Self::nvenc_preset_cli(self.preset).to_string(),
            _ => self.target_codec.preset_cli_value(self.preset).to_string(),
        }
    }

    pub fn effective_encopts(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.target_codec == TargetCodec::Av1
            && !self.backend.is_gpu()
            && self.av1_film_grain > 0
        {
            parts.push(format!("film-grain={}", self.av1_film_grain));
        }
        let trimmed = self.extra_encopts.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(":"))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub video_codec: String,
    pub width: u32,
    pub height: u32,
    pub duration_secs: f64,
    pub audio_streams: usize,
    pub subtitle_streams: usize,
    pub size_bytes: u64,
    pub bit_rate: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolChain {
    pub handbrake: Option<Vec<String>>,
    pub ffprobe: Option<Vec<String>>,
    pub ffmpeg: Option<Vec<String>>,
    pub vaapi_device: Option<String>,
    pub vaapi_gpu_name: Option<String>,
    pub nvenc_gpu_name: Option<String>,
}

impl ToolChain {
    pub fn detect() -> Self {
        let ffmpeg = detect_binary_cmd("ffmpeg");
        let (vaapi_device, vaapi_gpu_name) = detect_vaapi_gpu(ffmpeg.as_deref());
        let nvenc_gpu_name = detect_nvenc_gpu(ffmpeg.as_deref());
        Self {
            handbrake: detect_handbrake_cmd(),
            ffprobe: detect_binary_cmd("ffprobe"),
            ffmpeg,
            vaapi_device,
            vaapi_gpu_name,
            nvenc_gpu_name,
        }
    }

    pub fn handbrake_display(&self) -> String {
        match &self.handbrake {
            Some(cmd) => cmd.join(" "),
            None => "Not found".to_string(),
        }
    }

    pub fn supports_backend(&self, backend: EncodeBackend) -> bool {
        match backend {
            EncodeBackend::HandBrakeCpu => self.handbrake.is_some(),
            EncodeBackend::FfmpegCpu => self.ffmpeg.is_some(),
            EncodeBackend::FfmpegVaapi => self.ffmpeg.is_some() && self.vaapi_device.is_some(),
            EncodeBackend::FfmpegNvenc => self.ffmpeg.is_some() && self.nvenc_gpu_name.is_some(),
        }
    }

    pub fn gpu_label_for(&self, backend: EncodeBackend) -> String {
        match backend {
            EncodeBackend::FfmpegNvenc => self
                .nvenc_gpu_name
                .clone()
                .unwrap_or_else(|| "No NVIDIA GPU".to_string()),
            EncodeBackend::FfmpegVaapi => self
                .vaapi_gpu_name
                .clone()
                .or_else(|| self.vaapi_device.clone())
                .unwrap_or_else(|| "No VAAPI GPU".to_string()),
            _ => self.any_gpu_badge().unwrap_or_else(|| "CPU Only".to_string()),
        }
    }

    pub fn any_gpu_badge(&self) -> Option<String> {
        match (&self.vaapi_gpu_name, &self.nvenc_gpu_name) {
            (Some(v), Some(n)) => Some(format!("{v} + {n}")),
            (Some(v), None) => Some(format!("{v} (VAAPI)")),
            (None, Some(n)) => Some(format!("{n} (NVENC)")),
            (None, None) => self
                .vaapi_device
                .as_ref()
                .map(|d| format!("VAAPI ({d})")),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct EncodeProgress {
    pub pct: f32,
    pub fps: Option<f32>,
    pub eta: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyOutcome {
    Passed {
        checks: Vec<String>,
        savings_pct_tenths: i32,
    },
    SavingsTooSmall {
        savings_pct_tenths: i32,
        reason: String,
    },
    Failed {
        reason: String,
    },
}

fn default_target_codec_str() -> String {
    "hevc".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub timestamp_unix: u64,
    pub file_name: String,
    pub source_path: String,
    pub output_path: String,
    pub orig_codec: String,
    #[serde(default = "default_target_codec_str")]
    pub target_codec: String,
    pub orig_bytes: u64,
    pub new_bytes: u64,
    pub saved_bytes: i64,
    pub savings_pct: f64,
    pub elapsed_secs: f64,
    pub verify_summary: String,
    pub original_deleted: bool,
    pub rf: f32,
    pub preset: String,
}

fn command_succeeds(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn detect_binary_cmd(bin: &str) -> Option<Vec<String>> {
    if command_succeeds("which", &[bin]) {
        return Some(vec![bin.to_string()]);
    }
    if command_succeeds("which", &["distrobox-host-exec"])
        && command_succeeds("distrobox-host-exec", &["which", bin])
    {
        return Some(vec!["distrobox-host-exec".to_string(), bin.to_string()]);
    }
    None
}

pub fn detect_handbrake_cmd() -> Option<Vec<String>> {
    if command_succeeds("which", &["HandBrakeCLI"]) {
        return Some(vec!["HandBrakeCLI".to_string()]);
    }
    if command_succeeds("which", &["flatpak"])
        && command_succeeds("flatpak", &["info", "fr.handbrake.ghb"])
    {
        return Some(vec![
            "flatpak".to_string(),
            "run".to_string(),
            "--command=HandBrakeCLI".to_string(),
            "fr.handbrake.ghb".to_string(),
        ]);
    }
    if command_succeeds("which", &["distrobox-host-exec"])
        && command_succeeds(
            "distrobox-host-exec",
            &["flatpak", "info", "fr.handbrake.ghb"],
        )
    {
        return Some(vec![
            "distrobox-host-exec".to_string(),
            "flatpak".to_string(),
            "run".to_string(),
            "--command=HandBrakeCLI".to_string(),
            "fr.handbrake.ghb".to_string(),
        ]);
    }
    None
}

pub fn detect_vaapi_gpu(ffmpeg_cmd: Option<&[String]>) -> (Option<String>, Option<String>) {
    let Some(ffmpeg) = ffmpeg_cmd else {
        return (None, None);
    };
    let Some((prog, prefix)) = ffmpeg.split_first() else {
        return (None, None);
    };

    // Verify ffmpeg was built with VAAPI encoders
    let has_vaapi_enc = Command::new(prog)
        .args(prefix)
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout).contains("hevc_vaapi")
        });
    if !has_vaapi_enc {
        return (None, None);
    }

    // Find first accessible DRM render node
    let mut device = None;
    for candidate in ["/dev/dri/renderD128", "/dev/dri/renderD129"] {
        if Path::new(candidate).exists() {
            device = Some(candidate.to_string());
            break;
        }
    }
    let Some(dev) = device else {
        return (None, None);
    };

    // Try vainfo (direct or host-exec) to grab a friendly GPU name (e.g., "AMD Radeon RX 9070 XT")
    let mut gpu_name = None;
    for vainfo_cmd in [
        vec!["vainfo".to_string()],
        vec!["distrobox-host-exec".to_string(), "vainfo".to_string()],
    ] {
        if let Some((vp, vpre)) = vainfo_cmd.split_first() {
            if let Ok(out) = Command::new(vp)
                .args(vpre)
                .args(["--display", "drm", "--device", &dev])
                .output()
            {
                let text = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                for line in text.lines() {
                    if let Some(idx) = line.find("for ") {
                        let after = &line[idx + 4..];
                        let clean = after.split('(').next().unwrap_or(after).trim();
                        if !clean.is_empty() {
                            gpu_name = Some(clean.to_string());
                            break;
                        }
                    }
                }
                if gpu_name.is_some() {
                    break;
                }
            }
        }
    }

    (Some(dev), gpu_name)
}

pub fn detect_nvenc_gpu(ffmpeg_cmd: Option<&[String]>) -> Option<String> {
    let ffmpeg = ffmpeg_cmd?;
    let (prog, prefix) = ffmpeg.split_first()?;

    let has_nvenc = Command::new(prog)
        .args(prefix)
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| {
            o.status.success() && String::from_utf8_lossy(&o.stdout).contains("hevc_nvenc")
        });
    if !has_nvenc {
        return None;
    }

    for smi_cmd in [
        vec!["nvidia-smi".to_string()],
        vec!["distrobox-host-exec".to_string(), "nvidia-smi".to_string()],
    ] {
        if let Some((sp, spre)) = smi_cmd.split_first() {
            if let Ok(out) = Command::new(sp)
                .args(spre)
                .args(["--query-gpu=name", "--format=csv,noheader"])
                .output()
            {
                if out.status.success() {
                    if let Some(first) = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                    {
                        return Some(first.to_string());
                    }
                }
            }
        }
    }

    None
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// Resolve a local directory/file path or an already-mounted `smb://` URI.
pub fn resolve_target_path(raw_target: &str) -> Result<PathBuf, String> {
    let trimmed = raw_target.trim();
    if trimmed.is_empty() {
        return Err("Enter or select a directory path first.".to_string());
    }

    if !trimmed.starts_with("smb://") {
        let expanded = expand_tilde(trimmed);
        if !expanded.exists() {
            return Err(format!("Path does not exist: {}", expanded.display()));
        }
        return Ok(fs::canonicalize(&expanded).unwrap_or(expanded));
    }

    // Parse smb://[user@]host/share[/subpath]
    let without_scheme = &trimmed["smb://".len()..];
    let (authority, rest) = without_scheme
        .split_once('/')
        .ok_or_else(|| format!("Invalid SMB URL (missing share): {trimmed}"))?;
    let (user, host) = match authority.split_once('@') {
        Some((u, h)) => (Some(u.to_lowercase()), h.to_lowercase()),
        None => (None, authority.to_lowercase()),
    };
    let parts: Vec<String> = rest
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let Some(share) = parts.first() else {
        return Err(format!("Invalid SMB URL (missing share): {trimmed}"));
    };
    let share_lower = share.to_lowercase();
    let mut subpath = PathBuf::new();
    for seg in parts.iter().skip(1) {
        subpath.push(seg);
    }

    // 1) Check GVFS mounts
    let uid = current_uid_string();
    for base in [
        format!("/run/user/{uid}/gvfs"),
        format!("/run/host/run/user/{uid}/gvfs"),
    ] {
        let gvfs = Path::new(&base);
        if let Ok(entries) = fs::read_dir(gvfs) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if !name.starts_with("smb-share:") {
                    continue;
                }
                if name.contains(&format!("server={host}"))
                    && name.contains(&format!("share={share_lower}"))
                {
                    if let Some(ref u) = user {
                        if name.contains("user=") && !name.contains(&format!("user={u}")) {
                            continue;
                        }
                    }
                    let candidate = entry.path().join(&subpath);
                    if candidate.exists() {
                        return Ok(candidate);
                    }
                }
            }
        }
    }

    // 2) Check /proc/mounts for CIFS mounts
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let mut cols = line.split_whitespace();
            let (Some(src), Some(mnt), Some(fstype)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            if fstype != "cifs" {
                continue;
            }
            if src.to_lowercase().ends_with(&format!("/{share_lower}")) {
                let mnt_decoded = mnt.replace("\\040", " ");
                let candidate = Path::new(&mnt_decoded).join(&subpath);
                if candidate.exists() {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(format!(
        "SMB share is not mounted locally: {trimmed}. Mount it via `gio mount` or CIFS first."
    ))
}

fn current_uid_string() -> String {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(uid) = rest.split_whitespace().next() {
                    return uid.to_string();
                }
            }
        }
    }
    "1000".to_string()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn is_video_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            VIDEO_EXTENSIONS.contains(&lower.as_str())
        })
}

pub fn discover_videos(root: &Path) -> Vec<PathBuf> {
    if root.is_file() {
        return if is_video_extension(root) {
            vec![root.to_path_buf()]
        } else {
            Vec::new()
        };
    }

    let mut found = Vec::new();
    let walker = WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            if entry.file_type().is_dir() {
                !name.starts_with('.') && !SKIP_DIR_NAMES.contains(&name.as_ref())
            } else {
                true
            }
        });

    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if name.starts_with('.') || name.contains(".hevc_tmp") || name.ends_with(".hevc_bak") {
            continue;
        }
        let path = entry.into_path();
        if is_video_extension(&path) {
            found.push(path);
        }
    }

    found
}

pub fn ffprobe_file(ffprobe_cmd: &[String], path: &Path) -> Result<ProbeInfo, String> {
    let (prog, prefix) = ffprobe_cmd
        .split_first()
        .ok_or_else(|| "ffprobe command not configured".to_string())?;

    let output = Command::new(prog)
        .args(prefix)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .map_err(|e| format!("Failed to spawn ffprobe: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("ffprobe failed ({}): {stderr}", output.status));
    }

    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| format!("Invalid ffprobe JSON: {e}"))?;

    let streams = value
        .get("streams")
        .and_then(|s| s.as_array())
        .ok_or_else(|| "ffprobe returned no streams array".to_string())?;
    let format = value.get("format");

    let mut video_stream: Option<&serde_json::Value> = None;
    let mut audio_streams = 0usize;
    let mut subtitle_streams = 0usize;

    for s in streams {
        let codec_type = s.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
        let attached_pic = s
            .get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

        match codec_type {
            "video" if attached_pic == 0 => {
                if video_stream.is_none() {
                    video_stream = Some(s);
                }
            }
            "audio" => audio_streams += 1,
            "subtitle" => subtitle_streams += 1,
            _ => {}
        }
    }

    let video = video_stream.ok_or_else(|| "No primary video stream found".to_string())?;
    let video_codec = video
        .get("codec_name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_ascii_lowercase();
    let width = video.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let height = video.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;

    let duration_secs = format
        .and_then(|f| f.get("duration"))
        .or_else(|| video.get("duration"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);

    let bit_rate = format
        .and_then(|f| f.get("bit_rate"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    let size_bytes = fs::metadata(path)
        .map(|m| m.len())
        .map_err(|e| format!("Cannot stat {}: {e}", path.display()))?;

    Ok(ProbeInfo {
        video_codec,
        width,
        height,
        duration_secs,
        audio_streams,
        subtitle_streams,
        size_bytes,
        bit_rate,
    })
}

pub fn build_handbrake_args(
    hb_cmd: &[String],
    input: &Path,
    output: &Path,
    work_dir: &Path,
    cfg: &ConvertConfig,
) -> Vec<String> {
    let mut args = Vec::with_capacity(hb_cmd.len() + 30);

    // If running via flatpak, ensure the staging work_dir is explicitly accessible.
    if let Some(pos) = hb_cmd.iter().position(|a| a == "fr.handbrake.ghb") {
        args.extend_from_slice(&hb_cmd[..pos]);
        args.push(format!("--filesystem={}", work_dir.display()));
        args.extend_from_slice(&hb_cmd[pos..]);
    } else {
        args.extend_from_slice(hb_cmd);
    }

    let rf_str = if (cfg.rf - cfg.rf.round()).abs() < 0.01 {
        format!("{:.0}", cfg.rf)
    } else {
        format!("{:.1}", cfg.rf)
    };

    args.extend([
        "-i".to_string(),
        input.display().to_string(),
        "-o".to_string(),
        output.display().to_string(),
        "-f".to_string(),
        cfg.container.cli_format().to_string(),
        "-e".to_string(),
        cfg.handbrake_encoder().to_string(),
    ]);

    if cfg.target_codec == TargetCodec::ProRes {
        args.extend([
            "--encoder-profile".to_string(),
            cfg.prores_profile.cli_value().to_string(),
        ]);
    } else {
        args.extend([
            "-q".to_string(),
            rf_str,
            "--encoder-preset".to_string(),
            cfg.target_codec.preset_cli_value(cfg.preset).to_string(),
        ]);
    }

    if let Some(fps) = cfg.frame_rate_cap.max_fps() {
        args.extend(["-r".to_string(), fps.to_string(), "--pfr".to_string()]);
    } else {
        args.push("--vfr".to_string());
    }

    if let Some((max_w, max_h)) = cfg.max_resolution.bounds() {
        args.extend([
            "-X".to_string(),
            max_w.to_string(),
            "-Y".to_string(),
            max_h.to_string(),
        ]);
    }

    args.extend([
        "--crop-mode".to_string(),
        if cfg.auto_crop { "auto" } else { "none" }.to_string(),
    ]);

    if cfg.container == ContainerFormat::Mp4 {
        args.push("--optimize".to_string());
    }

    if let Some(tune) = cfg.tune.cli_value() {
        if cfg.target_codec.tune_options().contains(&cfg.tune) {
            args.extend(["--encoder-tune".to_string(), tune.to_string()]);
        }
    }

    if cfg.target_codec != TargetCodec::ProRes {
        if let Some(profile) = cfg
            .target_codec
            .profile_cli_value(cfg.bit_depth, cfg.profile)
        {
            args.extend(["--encoder-profile".to_string(), profile.to_string()]);
        }
    }

    if let Some(encopts) = cfg.effective_encopts() {
        args.extend(["-x".to_string(), encopts]);
    }

    if cfg.decomb {
        args.extend(["--comb-detect".to_string(), "--decomb".to_string()]);
    }

    if cfg.preserve_hdr && cfg.target_codec.supports_hdr_metadata(cfg.bit_depth) {
        args.extend(["--hdr-dynamic-metadata".to_string(), "all".to_string()]);
    }

    args.push("--markers".to_string());

    match cfg.audio_mode {
        AudioMode::CopyAll => {
            args.extend([
                "--all-audio".to_string(),
                "-E".to_string(),
                "copy".to_string(),
                "--audio-copy-mask".to_string(),
                AUDIO_COPY_MASK.to_string(),
                "--audio-fallback".to_string(),
                "av_aac".to_string(),
            ]);
        }
        AudioMode::Aac192 => {
            args.extend([
                "--all-audio".to_string(),
                "-E".to_string(),
                "av_aac".to_string(),
                "-B".to_string(),
                "192".to_string(),
            ]);
        }
        AudioMode::Aac128 => {
            args.extend([
                "--all-audio".to_string(),
                "-E".to_string(),
                "av_aac".to_string(),
                "-B".to_string(),
                "128".to_string(),
            ]);
        }
        AudioMode::Opus128 => {
            args.extend([
                "--all-audio".to_string(),
                "-E".to_string(),
                "opus".to_string(),
                "-B".to_string(),
                "128".to_string(),
            ]);
        }
    }

    if cfg.subtitle_mode == SubtitleMode::CopyAll {
        args.extend([
            "--all-subtitles".to_string(),
            "--subtitle-burned=none".to_string(),
        ]);
    }

    args
}

pub fn build_ffmpeg_args(
    ffmpeg_cmd: &[String],
    input: &Path,
    output: &Path,
    vaapi_device: Option<&str>,
    cfg: &ConvertConfig,
    emit_progress_pipe: bool,
) -> Vec<String> {
    let mut args = Vec::with_capacity(ffmpeg_cmd.len() + 36);
    args.extend_from_slice(ffmpeg_cmd);
    args.extend(["-y".to_string(), "-hide_banner".to_string(), "-v".to_string(), "error".to_string()]);

    let use_vaapi_hw =
        cfg.backend == EncodeBackend::FfmpegVaapi && cfg.target_codec != TargetCodec::ProRes;
    if use_vaapi_hw {
        let dev = vaapi_device.unwrap_or("/dev/dri/renderD128");
        args.extend(["-vaapi_device".to_string(), dev.to_string()]);
    }

    args.extend(["-i".to_string(), input.display().to_string()]);

    // Map primary video stream only (skips embedded cover-art MJPEG streams that break VAAPI),
    // plus all audio streams, optional subtitles, metadata & chapters.
    args.extend([
        "-map".to_string(),
        "0:v:0".to_string(),
        "-map".to_string(),
        "0:a?".to_string(),
    ]);
    if cfg.subtitle_mode == SubtitleMode::CopyAll {
        args.extend(["-map".to_string(), "0:s?".to_string()]);
        if cfg.container == ContainerFormat::Mkv {
            // Preserve embedded font attachments used by styled ASS/SSA subtitles in MKV
            args.extend(["-map".to_string(), "0:t?".to_string()]);
        }
    }
    args.extend([
        "-map_metadata".to_string(),
        "0".to_string(),
        "-map_chapters".to_string(),
        "0".to_string(),
    ]);

    if let Some(fps) = cfg.frame_rate_cap.max_fps() {
        args.extend(["-fpsmax".to_string(), fps.to_string()]);
    } else if cfg.container == ContainerFormat::Mkv {
        // Preserve original VFR / 23.976fps MKV timestamps without CFR frame duplication
        args.extend(["-fps_mode".to_string(), "passthrough".to_string()]);
    }

    let depth = cfg.effective_bit_depth();
    let mut base_filters: Vec<String> = Vec::new();
    if cfg.decomb {
        base_filters.push("yadif=mode=send_frame:parity=auto:deint=interlaced".to_string());
    }
    if let Some((max_w, max_h)) = cfg.max_resolution.bounds() {
        base_filters.push(format!(
            "scale='min({max_w},iw)':'min({max_h},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2"
        ));
    }

    let ff_enc = cfg.ffmpeg_encoder();
    if ff_enc == "prores_ks" {
        if !base_filters.is_empty() {
            args.extend(["-vf".to_string(), base_filters.join(",")]);
        }
        let pix_fmt = if cfg.prores_profile == ProResProfile::ProRes4444 {
            "yuva444p10le"
        } else {
            "yuv422p10le"
        };
        args.extend([
            "-c:v".to_string(),
            "prores_ks".to_string(),
            "-profile:v".to_string(),
            cfg.prores_profile.cli_value().to_string(),
            "-pix_fmt".to_string(),
            pix_fmt.to_string(),
        ]);
    } else if ff_enc == "libvpx-vp9" {
        if !base_filters.is_empty() {
            args.extend(["-vf".to_string(), base_filters.join(",")]);
        }
        let pix_fmt = match depth {
            BitDepth::Bit8 => "yuv420p",
            BitDepth::Bit10 => "yuv420p10le",
        };
        args.extend([
            "-c:v".to_string(),
            "libvpx-vp9".to_string(),
            "-pix_fmt".to_string(),
            pix_fmt.to_string(),
            "-crf".to_string(),
            format!("{}", cfg.rf.round() as i32),
            "-b:v".to_string(),
            "0".to_string(),
            "-cpu-used".to_string(),
            TargetCodec::vp9_cpu_used(cfg.preset).to_string(),
            "-row-mt".to_string(),
            "1".to_string(),
        ]);
    } else {
        match cfg.backend {
            EncodeBackend::FfmpegVaapi => {
                let upload_fmt = match depth {
                    BitDepth::Bit8 => "nv12",
                    BitDepth::Bit10 => "p010",
                };
                base_filters.push(format!("format={upload_fmt}"));
                base_filters.push("hwupload".to_string());
                args.extend([
                    "-vf".to_string(),
                    base_filters.join(","),
                    "-c:v".to_string(),
                    ff_enc.to_string(),
                    "-rc_mode".to_string(),
                    "CQP".to_string(),
                ]);

                let q_int = cfg.rf.round() as i32;
                if matches!(cfg.target_codec, TargetCodec::Av1 | TargetCodec::Vp9) {
                    args.extend(["-global_quality".to_string(), q_int.to_string()]);
                } else {
                    args.extend(["-qp".to_string(), q_int.to_string()]);
                }

                if cfg.target_codec == TargetCodec::Hevc {
                    args.extend(["-bf".to_string(), "2".to_string()]);
                }

                if let Some(profile) = cfg.target_codec.profile_cli_value(depth, cfg.profile) {
                    args.extend(["-profile:v".to_string(), profile.to_string()]);
                }
            }
            EncodeBackend::FfmpegNvenc => {
                let pix_fmt = match depth {
                    BitDepth::Bit8 => "yuv420p",
                    BitDepth::Bit10 => "p010le",
                };
                if !base_filters.is_empty() {
                    args.extend(["-vf".to_string(), base_filters.join(",")]);
                }
                let cq_int = cfg.rf.round() as i32;
                let nv_preset = ConvertConfig::nvenc_preset_cli(cfg.preset);
                args.extend([
                    "-c:v".to_string(),
                    ff_enc.to_string(),
                    "-pix_fmt".to_string(),
                    pix_fmt.to_string(),
                    "-preset".to_string(),
                    nv_preset.to_string(),
                    "-tune".to_string(),
                    "hq".to_string(),
                    "-rc".to_string(),
                    "vbr".to_string(),
                    "-cq".to_string(),
                    cq_int.to_string(),
                    "-b:v".to_string(),
                    "0".to_string(),
                    "-spatial-aq".to_string(),
                    "1".to_string(),
                ]);

                if matches!(cfg.preset, EncoderPreset::Slow | EncoderPreset::Slower) {
                    args.extend(["-multipass".to_string(), "qres".to_string()]);
                }

                if let Some(profile) = cfg.target_codec.profile_cli_value(depth, cfg.profile) {
                    args.extend(["-profile:v".to_string(), profile.to_string()]);
                } else if cfg.target_codec == TargetCodec::Hevc && depth == BitDepth::Bit10 {
                    args.extend(["-profile:v".to_string(), "main10".to_string()]);
                }
            }
            EncodeBackend::FfmpegCpu | EncodeBackend::HandBrakeCpu => {
                let pix_fmt = match depth {
                    BitDepth::Bit8 => "yuv420p",
                    BitDepth::Bit10 => "yuv420p10le",
                };
                if !base_filters.is_empty() {
                    args.extend(["-vf".to_string(), base_filters.join(",")]);
                }
                let crf_str = if (cfg.rf - cfg.rf.round()).abs() < 0.01 {
                    format!("{:.0}", cfg.rf)
                } else {
                    format!("{:.1}", cfg.rf)
                };
                args.extend([
                    "-c:v".to_string(),
                    ff_enc.to_string(),
                    "-pix_fmt".to_string(),
                    pix_fmt.to_string(),
                    "-crf".to_string(),
                    crf_str,
                    "-preset".to_string(),
                    cfg.target_codec.preset_cli_value(cfg.preset).to_string(),
                ]);

                if cfg.target_codec != TargetCodec::Av1 {
                    if let Some(tune) = cfg.tune.cli_value() {
                        if cfg.target_codec.tune_options().contains(&cfg.tune) {
                            args.extend(["-tune".to_string(), tune.to_string()]);
                        }
                    }
                    if let Some(profile) = cfg.target_codec.profile_cli_value(depth, cfg.profile) {
                        args.extend(["-profile:v".to_string(), profile.to_string()]);
                    }
                }

                if let Some(encopts) = cfg.effective_encopts() {
                    let param_flag = match cfg.target_codec {
                        TargetCodec::H264 => "-x264-params",
                        TargetCodec::Hevc => "-x265-params",
                        TargetCodec::Av1 => "-svtav1-params",
                        TargetCodec::Vp9 | TargetCodec::ProRes => "-x265-params",
                    };
                    if matches!(
                        cfg.target_codec,
                        TargetCodec::H264 | TargetCodec::Hevc | TargetCodec::Av1
                    ) {
                        args.extend([param_flag.to_string(), encopts]);
                    }
                }
            }
        }
    }

    // Audio tracks
    match cfg.audio_mode {
        AudioMode::CopyAll => {
            args.extend(["-c:a".to_string(), "copy".to_string()]);
        }
        AudioMode::Aac192 => {
            args.extend([
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "192k".to_string(),
            ]);
        }
        AudioMode::Aac128 => {
            args.extend([
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "128k".to_string(),
            ]);
        }
        AudioMode::Opus128 => {
            args.extend([
                "-c:a".to_string(),
                "libopus".to_string(),
                "-b:a".to_string(),
                "128k".to_string(),
            ]);
        }
    }

    // Subtitles & MKV font attachments
    if cfg.subtitle_mode == SubtitleMode::CopyAll && cfg.container != ContainerFormat::Webm {
        let sub_codec = match cfg.container {
            ContainerFormat::Mkv => "copy",
            ContainerFormat::Mp4 => "mov_text",
            ContainerFormat::Webm => "webvtt",
        };
        args.extend(["-c:s".to_string(), sub_codec.to_string()]);
        if cfg.container == ContainerFormat::Mkv {
            args.extend(["-c:t".to_string(), "copy".to_string()]);
        }
    }

    if cfg.container == ContainerFormat::Mp4 {
        args.extend(["-movflags".to_string(), "+faststart".to_string()]);
    }

    if emit_progress_pipe {
        args.extend(["-progress".to_string(), "pipe:1".to_string(), "-nostats".to_string()]);
    }

    args.push(output.display().to_string());
    args
}

pub fn build_encode_preview(cfg: &ConvertConfig, vaapi_device: Option<&str>) -> String {
    let ext = cfg.container.extension();
    let sample_out = format!("<output>.{ext}");
    let args = match cfg.backend {
        EncodeBackend::HandBrakeCpu => build_handbrake_args(
            &["HandBrakeCLI".to_string()],
            Path::new("<input>"),
            Path::new(&sample_out),
            Path::new("<staging>"),
            cfg,
        ),
        EncodeBackend::FfmpegCpu | EncodeBackend::FfmpegVaapi | EncodeBackend::FfmpegNvenc => {
            build_ffmpeg_args(
                &["ffmpeg".to_string()],
                Path::new("<input>"),
                Path::new(&sample_out),
                vaapi_device,
                cfg,
                false,
            )
        }
    };
    args.join(" ")
}

pub fn run_ffmpeg_with_progress<F>(
    full_cmd: &[String],
    total_duration_secs: f64,
    log_path: &Path,
    stop_flag: &Arc<AtomicBool>,
    active_child: &Arc<Mutex<Option<Child>>>,
    mut on_progress: F,
) -> Result<i32, String>
where
    F: FnMut(EncodeProgress),
{
    let (prog, rest) = full_cmd
        .split_first()
        .ok_or_else(|| "Empty ffmpeg command".to_string())?;

    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let log_file = File::create(log_path)
        .map_err(|e| format!("Failed creating ffmpeg log {}: {e}", log_path.display()))?;

    let mut child = Command::new(prog)
        .args(rest)
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log_file))
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg ({prog}): {e}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture ffmpeg stdout".to_string())?;

    {
        let mut slot = active_child.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(child);
    }

    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    let mut cur_fps: Option<f32> = None;
    let mut cur_speed: Option<f64> = None;
    let mut cur_out_us: i64 = 0;
    let mut last_emit = std::time::Instant::now() - Duration::from_secs(1);

    loop {
        if stop_flag.load(Ordering::Relaxed) {
            let mut slot = active_child.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut ch) = *slot {
                let _ = ch.kill();
            }
            break;
        }
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                while let Some(sep) = buf.iter().position(|&b| b == b'\n') {
                    let line = String::from_utf8_lossy(&buf[..sep]).trim().to_string();
                    buf.drain(..=sep);
                    if let Some((k, v)) = line.split_once('=') {
                        match k.trim() {
                            "fps" => {
                                if let Ok(f) = v.trim().parse::<f32>() {
                                    if f > 0.0 {
                                        cur_fps = Some(f);
                                    }
                                }
                            }
                            "speed" => {
                                let clean = v.trim().trim_end_matches('x');
                                if let Ok(sp) = clean.parse::<f64>() {
                                    if sp > 0.01 {
                                        cur_speed = Some(sp);
                                    }
                                }
                            }
                            "out_time_us" => {
                                if let Ok(us) = v.trim().parse::<i64>() {
                                    if us >= 0 {
                                        cur_out_us = us;
                                    }
                                }
                            }
                            "progress" => {
                                let done = v.trim() == "end";
                                let out_secs = cur_out_us as f64 / 1_000_000.0;
                                let pct = if done {
                                    100.0
                                } else if total_duration_secs > 0.0 {
                                    ((out_secs / total_duration_secs) * 100.0).clamp(0.0, 99.9)
                                        as f32
                                } else {
                                    0.0
                                };
                                let eta = if done {
                                    Some("0s".to_string())
                                } else if let Some(sp) = cur_speed {
                                    let rem = (total_duration_secs - out_secs).max(0.0);
                                    Some(format_duration(rem / sp))
                                } else {
                                    None
                                };
                                if done || last_emit.elapsed() >= Duration::from_millis(200) {
                                    on_progress(EncodeProgress {
                                        pct,
                                        fps: cur_fps,
                                        eta,
                                    });
                                    last_emit = std::time::Instant::now();
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    let exit_code = {
        let mut slot = active_child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut ch) = slot.take() {
            ch.wait()
                .map(|s| s.code().unwrap_or(-1))
                .map_err(|e| format!("Failed waiting for ffmpeg: {e}"))?
        } else {
            -1
        }
    };

    Ok(exit_code)
}

/// Parses HandBrakeCLI stdout lines like:
/// `Encoding: task 1 of 1, 45.23 % (120.50 fps, avg 115.20 fps, ETA 00h01m23s)`
pub fn parse_handbrake_progress(line: &str) -> Option<EncodeProgress> {
    let trimmed = line.trim();
    if !trimmed.starts_with("Encoding:") {
        return None;
    }

    let pct_pos = trimmed.find('%')?;
    let before_pct = trimmed[..pct_pos].trim_end();
    let pct_token = before_pct
        .rsplit(|c: char| c == ',' || c.is_whitespace())
        .next()?;
    let pct = pct_token.parse::<f32>().ok()?.clamp(0.0, 100.0);

    let mut fps = None;
    let mut eta = None;

    if let Some(open) = trimmed.find('(') {
        if let Some(close) = trimmed[open + 1..].find(')') {
            let inside = &trimmed[open + 1..open + 1 + close];
            for part in inside.split(',') {
                let p = part.trim();
                if p.starts_with("avg ") {
                    continue;
                } else if let Some(num) = p.strip_suffix(" fps") {
                    fps = num.trim().parse::<f32>().ok();
                } else if let Some(rest) = p.strip_prefix("ETA ") {
                    eta = Some(rest.trim().to_string());
                }
            }
        }
    }

    Some(EncodeProgress { pct, fps, eta })
}

pub fn run_handbrake_with_progress<F>(
    full_cmd: &[String],
    log_path: &Path,
    stop_flag: &Arc<AtomicBool>,
    active_child: &Arc<Mutex<Option<Child>>>,
    mut on_progress: F,
) -> Result<i32, String>
where
    F: FnMut(EncodeProgress),
{
    let (prog, rest) = full_cmd
        .split_first()
        .ok_or_else(|| "Empty HandBrakeCLI command".to_string())?;

    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let log_file = File::create(log_path)
        .map_err(|e| format!("Failed creating HandBrake log {}: {e}", log_path.display()))?;

    let mut child = Command::new(prog)
        .args(rest)
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log_file))
        .spawn()
        .map_err(|e| format!("Failed to spawn HandBrakeCLI ({prog}): {e}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture HandBrakeCLI stdout".to_string())?;

    {
        let mut slot = active_child.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(child);
    }

    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    let mut last_emit = std::time::Instant::now() - Duration::from_secs(1);

    loop {
        if stop_flag.load(Ordering::Relaxed) {
            let mut slot = active_child.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut ch) = *slot {
                let _ = ch.kill();
            }
            break;
        }
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                while let Some(sep) = buf.iter().position(|&b| b == b'\r' || b == b'\n') {
                    let line = String::from_utf8_lossy(&buf[..sep]).trim().to_string();
                    buf.drain(..=sep);
                    if let Some(progress) = parse_handbrake_progress(&line) {
                        if last_emit.elapsed() >= Duration::from_millis(200) || progress.pct >= 99.9
                        {
                            on_progress(progress);
                            last_emit = std::time::Instant::now();
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    let exit_code = {
        let mut slot = active_child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut ch) = slot.take() {
            ch.wait()
                .map(|s| s.code().unwrap_or(-1))
                .map_err(|e| format!("Failed waiting for HandBrakeCLI: {e}"))?
        } else {
            -1
        }
    };

    Ok(exit_code)
}

/// Verifies a converted video output before allowing original deletion or replacement.
pub fn verify_output(
    tools: &ToolChain,
    orig: &ProbeInfo,
    out_path: &Path,
    target_codec: TargetCodec,
    subtitle_mode: SubtitleMode,
    min_savings_pct: f32,
    verify_mode: VerifyMode,
) -> (VerifyOutcome, Option<ProbeInfo>) {
    let meta = match fs::metadata(out_path) {
        Ok(m) if m.len() > 0 => m,
        _ => {
            return (
                VerifyOutcome::Failed {
                    reason: "Output file is missing or 0 bytes.".to_string(),
                },
                None,
            );
        }
    };
    let _ = meta;

    let Some(ref ffprobe_cmd) = tools.ffprobe else {
        return (
            VerifyOutcome::Failed {
                reason: "ffprobe not found — refusing to trust output without verification."
                    .to_string(),
            },
            None,
        );
    };

    let out_info = match ffprobe_file(ffprobe_cmd, out_path) {
        Ok(info) => info,
        Err(err) => {
            return (
                VerifyOutcome::Failed {
                    reason: format!("ffprobe failed on output: {err}"),
                },
                None,
            );
        }
    };

    let mut checks = Vec::new();

    let expected_codec = target_codec.ffprobe_codec_name();
    if out_info.video_codec != expected_codec {
        return (
            VerifyOutcome::Failed {
                reason: format!(
                    "Expected {} ({expected_codec}) video stream, got '{}'.",
                    target_codec.label(),
                    out_info.video_codec
                ),
            },
            Some(out_info),
        );
    }
    checks.push(format!("codec={expected_codec}"));

    if out_info.width == 0 || out_info.height == 0 {
        return (
            VerifyOutcome::Failed {
                reason: format!(
                    "Invalid video dimensions: {}x{}.",
                    out_info.width, out_info.height
                ),
            },
            Some(out_info),
        );
    }
    checks.push(format!("{}x{}", out_info.width, out_info.height));

    if orig.duration_secs > 0.0 {
        let tol = (orig.duration_secs * 0.02).max(5.0);
        let diff = (out_info.duration_secs - orig.duration_secs).abs();
        if diff > tol {
            return (
                VerifyOutcome::Failed {
                    reason: format!(
                        "Duration mismatch: orig {:.1}s vs out {:.1}s (diff {:.1}s > tol {:.1}s)",
                        orig.duration_secs, out_info.duration_secs, diff, tol
                    ),
                },
                Some(out_info),
            );
        }
        checks.push(format!("dur={:.1}s", out_info.duration_secs));
    }

    if orig.audio_streams > 0 && out_info.audio_streams < orig.audio_streams {
        return (
            VerifyOutcome::Failed {
                reason: format!(
                    "Audio tracks lost: orig had {}, output has {}.",
                    orig.audio_streams, out_info.audio_streams
                ),
            },
            Some(out_info),
        );
    }
    if orig.audio_streams > 0 {
        checks.push(format!("audio={}", out_info.audio_streams));
    }

    if subtitle_mode == SubtitleMode::CopyAll
        && orig.subtitle_streams > 0
        && out_info.subtitle_streams < orig.subtitle_streams
    {
        return (
            VerifyOutcome::Failed {
                reason: format!(
                    "Subtitle tracks lost: orig had {}, output has {}.",
                    orig.subtitle_streams, out_info.subtitle_streams
                ),
            },
            Some(out_info),
        );
    }
    if subtitle_mode == SubtitleMode::CopyAll && orig.subtitle_streams > 0 {
        checks.push(format!("subs={}", out_info.subtitle_streams));
    }

    if verify_mode == VerifyMode::DeepDecode {
        match verify_decode_with_ffmpeg(tools, out_path, out_info.duration_secs) {
            Ok(detail) => checks.push(detail),
            Err(err) => {
                return (
                    VerifyOutcome::Failed {
                        reason: format!("Deep decode check failed: {err}"),
                    },
                    Some(out_info),
                );
            }
        }
    }

    let savings_pct = if orig.size_bytes > 0 {
        (1.0 - (out_info.size_bytes as f64 / orig.size_bytes as f64)) * 100.0
    } else {
        0.0
    };
    let savings_pct_tenths = (savings_pct * 10.0).round() as i32;

    if savings_pct < f64::from(min_savings_pct) {
        return (
            VerifyOutcome::SavingsTooSmall {
                savings_pct_tenths,
                reason: format!(
                    "Savings {:.1}% below threshold {:.1}% ({} -> {})",
                    savings_pct,
                    min_savings_pct,
                    format_bytes(orig.size_bytes),
                    format_bytes(out_info.size_bytes)
                ),
            },
            Some(out_info),
        );
    }

    (
        VerifyOutcome::Passed {
            checks,
            savings_pct_tenths,
        },
        Some(out_info),
    )
}

fn filter_real_decode_errors(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .filter(|line| {
            if line.is_empty() {
                return false;
            }
            // Ignore benign timestamp-quantization warnings emitted only by FFmpeg's null muxer
            // after input seeking (-ss) on 1ms-timebase MKV/VFR streams when the decoder exited 0.
            let is_null_muxer_dts = line.starts_with("[null @")
                && line.contains("non monotonically increasing dts to muxer");
            !is_null_muxer_dts
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn verify_decode_with_ffmpeg(
    tools: &ToolChain,
    out_path: &Path,
    duration_secs: f64,
) -> Result<String, String> {
    let Some(ref ffmpeg_cmd) = tools.ffmpeg else {
        return Err("ffmpeg not found for Deep Decode verification".to_string());
    };
    let (prog, prefix) = ffmpeg_cmd
        .split_first()
        .ok_or_else(|| "Empty ffmpeg command".to_string())?;

    // For short clips (<= 180s), decode the entire video stream to null.
    // For longer videos, decode 3 slices (start, middle, near-end, 10s each) so verification stays snappy.
    let checkpoints: Vec<(f64, Option<f64>)> = if duration_secs <= 180.0 || duration_secs <= 0.0 {
        vec![(0.0, None)]
    } else {
        let mid = (duration_secs * 0.5).max(1.0);
        let tail = (duration_secs - 12.0).max(1.0);
        vec![(0.0, Some(10.0)), (mid, Some(10.0)), (tail, Some(10.0))]
    };

    for (start_sec, span) in &checkpoints {
        let mut cmd = Command::new(prog);
        cmd.args(prefix);
        cmd.args(["-v", "error", "-xerror", "-err_detect", "explode"]);
        if *start_sec > 0.0 {
            cmd.args(["-ss", &format!("{start_sec:.2}")]);
        }
        cmd.arg("-i").arg(out_path);
        if let Some(t) = span {
            cmd.args(["-t", &format!("{t:.1}")]);
        }
        cmd.args(["-map", "0:v:0", "-fps_mode", "passthrough", "-f", "null", "-"]);

        let out = cmd
            .output()
            .map_err(|e| format!("Failed spawning ffmpeg decode check: {e}"))?;
        let raw_stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let real_errors = if out.status.success() {
            filter_real_decode_errors(&raw_stderr)
        } else {
            raw_stderr
        };
        if !out.status.success() || !real_errors.is_empty() {
            let excerpt: String = real_errors.chars().take(240).collect();
            return Err(format!(
                "decode error at {start_sec:.0}s (exit {}): {}",
                out.status,
                if excerpt.is_empty() {
                    "non-zero exit".to_string()
                } else {
                    excerpt
                }
            ));
        }
    }

    if checkpoints.len() == 1 {
        Ok("decode=full-ok".to_string())
    } else {
        Ok("decode=3pt-ok".to_string())
    }
}

pub fn copy_with_verify(src: &Path, dst: &Path) -> Result<u64, String> {
    let expected = fs::metadata(src)
        .map_err(|e| format!("Cannot stat {}: {e}", src.display()))?
        .len();
    fs::copy(src, dst).map_err(|e| {
        format!(
            "Failed copying {} -> {}: {e}",
            src.display(),
            dst.display()
        )
    })?;
    let actual = fs::metadata(dst)
        .map_err(|e| format!("Cannot verify copied file {}: {e}", dst.display()))?
        .len();
    if actual != expected {
        let _ = fs::remove_file(dst);
        return Err(format!(
            "Copy size mismatch for {}: expected {expected} bytes, got {actual}",
            dst.display()
        ));
    }
    Ok(actual)
}

/// Safely copies a verified local output into the destination folder, checks exact size,
/// and either keeps the original (renaming `.mkv` original to `.hevc_bak`) or atomically swaps
/// and deletes the original.
pub fn safe_finalize_output(
    orig_path: &Path,
    local_out: &Path,
    container: ContainerFormat,
    policy: OriginalPolicy,
) -> Result<(PathBuf, bool), String> {
    let target_path = orig_path.with_extension(container.extension());
    let same_path = target_path == orig_path;

    if !same_path && target_path.exists() {
        return Err(format!(
            "Target {} already exists alongside {} — refusing to overwrite.",
            target_path.display(),
            orig_path.display()
        ));
    }

    let temp_dest = in_place_temp_path(orig_path, container)?;
    let already_in_place = local_out == temp_dest;

    let final_bytes = if already_in_place {
        fs::metadata(&temp_dest)
            .map_err(|e| format!("Cannot stat in-place output {}: {e}", temp_dest.display()))?
            .len()
    } else {
        if temp_dest.exists() {
            let _ = fs::remove_file(&temp_dest);
        }
        copy_with_verify(local_out, &temp_dest)?
    };
    if final_bytes == 0 {
        let _ = fs::remove_file(&temp_dest);
        return Err("Destination output ended up 0 bytes — aborting before touching original.".into());
    }

    // Preserve modified timestamp best-effort.
    if let Ok(orig_meta) = fs::metadata(orig_path) {
        if let Ok(mtime) = orig_meta.modified() {
            if let Ok(f) = fs::OpenOptions::new().write(true).open(&temp_dest) {
                let _ = f.set_modified(mtime);
            }
        }
    }

    match policy {
        OriginalPolicy::KeepOriginal => {
            if same_path {
                let bak = backup_path_for(orig_path);
                fs::rename(orig_path, &bak).map_err(|e| {
                    let _ = fs::remove_file(&temp_dest);
                    format!("Failed renaming original to backup {}: {e}", bak.display())
                })?;
                if let Err(e) = fs::rename(&temp_dest, &target_path) {
                    let _ = fs::rename(&bak, orig_path);
                    let _ = fs::remove_file(&temp_dest);
                    return Err(format!("Failed moving verified output into place: {e}"));
                }
            } else {
                fs::rename(&temp_dest, &target_path).map_err(|e| {
                    let _ = fs::remove_file(&temp_dest);
                    format!("Failed moving verified output into place: {e}")
                })?;
            }
            Ok((target_path, false))
        }
        OriginalPolicy::DeleteAfterVerify => {
            if same_path {
                let bak = backup_path_for(orig_path);
                fs::rename(orig_path, &bak).map_err(|e| {
                    let _ = fs::remove_file(&temp_dest);
                    format!("Failed staging original for safe swap: {e}")
                })?;
                if let Err(e) = fs::rename(&temp_dest, &target_path) {
                    let _ = fs::rename(&bak, orig_path);
                    let _ = fs::remove_file(&temp_dest);
                    return Err(format!(
                        "Failed placing verified output (original restored): {e}"
                    ));
                }
                fs::remove_file(&bak).map_err(|e| {
                    format!(
                        "New HEVC file is in place, but failed removing backup {}: {e}",
                        bak.display()
                    )
                })?;
            } else {
                fs::rename(&temp_dest, &target_path).map_err(|e| {
                    let _ = fs::remove_file(&temp_dest);
                    format!("Failed moving verified output into place: {e}")
                })?;
                fs::remove_file(orig_path).map_err(|e| {
                    format!(
                        "New HEVC file is in place, but failed deleting original {}: {e}",
                        orig_path.display()
                    )
                })?;
            }
            Ok((target_path, true))
        }
    }
}

fn backup_path_for(orig: &Path) -> PathBuf {
    let mut name = orig.file_name().unwrap_or_default().to_os_string();
    name.push(".hevc_bak");
    orig.with_file_name(name)
}

pub fn unix_timestamp_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn format_bytes(bytes: u64) -> String {
    format_bytes_signed(bytes as i64)
}

pub fn format_bytes_signed(bytes: i64) -> String {
    let neg = bytes < 0;
    let mut val = (bytes as f64).abs();
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    for (idx, unit) in units.iter().enumerate() {
        if val < 1024.0 || idx == units.len() - 1 {
            let sign = if neg { "-" } else { "" };
            return if idx == 0 {
                format!("{sign}{val:.0} {unit}")
            } else {
                format!("{sign}{val:.2} {unit}")
            };
        }
        val /= 1024.0;
    }
    format!("{bytes} B")
}

pub fn format_duration(seconds: f64) -> String {
    if seconds <= 0.0 || !seconds.is_finite() {
        return "0s".to_string();
    }
    let total = seconds.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

pub fn generate_markdown_report(
    target_dir: &str,
    records: &[HistoryRecord],
) -> String {
    let mut out = String::new();
    let total_orig: u64 = records.iter().map(|r| r.orig_bytes).sum();
    let total_new: u64 = records.iter().map(|r| r.new_bytes).sum();
    let total_saved: i64 = total_orig as i64 - total_new as i64;
    let total_pct = if total_orig > 0 {
        (total_saved as f64 / total_orig as f64) * 100.0
    } else {
        0.0
    };

    out.push_str("# Media Migration Savings Report\n\n");
    out.push_str(&format!("- **Target:** `{target_dir}`\n"));
    out.push_str(&format!("- **Converted Files:** {}\n", records.len()));
    out.push_str(&format!("- **Before (Original):** {}\n", format_bytes(total_orig)));
    out.push_str(&format!("- **After (Converted):** {}\n", format_bytes(total_new)));
    out.push_str(&format!(
        "- **Total Saved:** {} ({:.1}%)\n\n",
        format_bytes_signed(total_saved),
        total_pct
    ));
    out.push_str(
        "| File | Codec | Before | After | Saved | Delta | Verified | Original |\n",
    );
    out.push_str("| --- | --- | ---: | ---: | ---: | ---: | --- | --- |\n");

    for r in records {
        let orig_action = if r.original_deleted { "Deleted" } else { "Kept" };
        out.push_str(&format!(
            "| {} | {} -> {} | {} | {} | {} | -{:.1}% | {} | {} |\n",
            r.file_name.replace('|', "\\|"),
            r.orig_codec,
            r.target_codec,
            format_bytes(r.orig_bytes),
            format_bytes(r.new_bytes),
            format_bytes_signed(r.saved_bytes),
            r.savings_pct,
            r.verify_summary,
            orig_action
        ));
    }

    out
}

pub fn generate_csv_report(records: &[HistoryRecord]) -> String {
    let mut out = String::from(
        "file_name,orig_codec,target_codec,orig_bytes,new_bytes,saved_bytes,savings_pct,elapsed_secs,verify_summary,original_deleted,rf,preset\n",
    );
    for r in records {
        let esc = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        out.push_str(&format!(
            "{},{},{},{},{},{},{:.2},{:.1},{},{},{:.1},{}\n",
            esc(&r.file_name),
            esc(&r.orig_codec),
            esc(&r.target_codec),
            r.orig_bytes,
            r.new_bytes,
            r.saved_bytes,
            r.savings_pct,
            r.elapsed_secs,
            esc(&r.verify_summary),
            r.original_deleted,
            r.rf,
            esc(&r.preset)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_handbrake_progress_lines() {
        let line = "Encoding: task 1 of 1, 45.23 % (120.50 fps, avg 115.20 fps, ETA 00h01m23s)";
        let p = parse_handbrake_progress(line).expect("should parse progress");
        assert!((p.pct - 45.23).abs() < 0.01);
        assert_eq!(p.fps, Some(120.50));
        assert_eq!(p.eta.as_deref(), Some("00h01m23s"));

        let simple = "Encoding: task 1 of 1, 100.00 %";
        let p2 = parse_handbrake_progress(simple).expect("should parse simple line");
        assert!((p2.pct - 100.0).abs() < 0.01);
        assert_eq!(p2.fps, None);
    }

    #[test]
    fn formats_bytes_and_durations_cleanly() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GiB");
        assert_eq!(format_bytes_signed(-1024 * 1024), "-1.00 MiB");
        assert_eq!(format_duration(45.0), "45s");
        assert_eq!(format_duration(125.0), "2m 05s");
        assert_eq!(format_duration(3665.0), "1h 01m 05s");
    }

    #[test]
    fn safe_finalize_keeps_and_deletes_originals_safely() {
        let base = std::env::temp_dir().join(format!(
            "hevc_migrator_finalize_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        // Case 1: KeepOriginal on .mkv -> original becomes .mkv.hevc_bak
        let orig_mkv = base.join("clip1.mkv");
        let staged1 = base.join("staged1.mkv");
        fs::write(&orig_mkv, b"original-mkv-bytes-123456").unwrap();
        fs::write(&staged1, b"new-hevc-bytes").unwrap();

        let (final1, deleted1) = safe_finalize_output(
            &orig_mkv,
            &staged1,
            ContainerFormat::Mkv,
            OriginalPolicy::KeepOriginal,
        )
        .unwrap();
        assert_eq!(final1, orig_mkv);
        assert!(!deleted1);
        assert_eq!(fs::read(&orig_mkv).unwrap(), b"new-hevc-bytes");
        let bak = base.join("clip1.mkv.hevc_bak");
        assert!(bak.exists());
        assert_eq!(fs::read(&bak).unwrap(), b"original-mkv-bytes-123456");

        // Case 2: DeleteAfterVerify on .mp4 -> new .mkv placed, original .mp4 deleted
        let orig_mp4 = base.join("clip2.mp4");
        let staged2 = base.join("staged2.mkv");
        fs::write(&orig_mp4, b"original-mp4-bytes").unwrap();
        fs::write(&staged2, b"new-hevc-2").unwrap();

        let (final2, deleted2) = safe_finalize_output(
            &orig_mp4,
            &staged2,
            ContainerFormat::Mkv,
            OriginalPolicy::DeleteAfterVerify,
        )
        .unwrap();
        assert_eq!(final2, base.join("clip2.mkv"));
        assert!(deleted2);
        assert!(!orig_mp4.exists());
        assert_eq!(fs::read(&final2).unwrap(), b"new-hevc-2");

        // Case 3: DeleteAfterVerify on .mkv -> swapped cleanly, backup deleted
        let orig_mkv3 = base.join("clip3.mkv");
        let staged3 = base.join("staged3.mkv");
        fs::write(&orig_mkv3, b"original-mkv-3").unwrap();
        fs::write(&staged3, b"new-hevc-3").unwrap();

        let (final3, deleted3) = safe_finalize_output(
            &orig_mkv3,
            &staged3,
            ContainerFormat::Mkv,
            OriginalPolicy::DeleteAfterVerify,
        )
        .unwrap();
        assert_eq!(final3, orig_mkv3);
        assert!(deleted3);
        assert_eq!(fs::read(&orig_mkv3).unwrap(), b"new-hevc-3");
        assert!(!base.join("clip3.mkv.hevc_bak").exists());

        // Case 4: In-Place direct swap (local_out == .hevc_tmp_clip4.mkv, zero copy)
        let orig_mkv4 = base.join("clip4.mkv");
        let in_place_tmp = in_place_temp_path(&orig_mkv4, ContainerFormat::Mkv).unwrap();
        fs::write(&orig_mkv4, b"original-mkv-4").unwrap();
        fs::write(&in_place_tmp, b"in-place-hevc-4").unwrap();

        let (final4, deleted4) = safe_finalize_output(
            &orig_mkv4,
            &in_place_tmp,
            ContainerFormat::Mkv,
            OriginalPolicy::DeleteAfterVerify,
        )
        .unwrap();
        assert_eq!(final4, orig_mkv4);
        assert!(deleted4);
        assert!(!in_place_tmp.exists());
        assert_eq!(fs::read(&orig_mkv4).unwrap(), b"in-place-hevc-4");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_local_vs_network_mounts_from_proc_mounts() {
        let sample = "\
/dev/nvme0n1p3 /var/home btrfs rw,relatime 0 0\n\
systemd-1 /var/mnt/holo/share autofs rw 0 0\n\
//nas/Share /var/mnt/holo/share cifs rw,vers=3.1.1 0 0\n\
gvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0\n";

        let local = parse_mount_info_from_proc_mounts(sample, Path::new("/var/home/user/Videos"));
        assert!(local.is_local);
        assert_eq!(local.fstype, "btrfs");

        let cifs = parse_mount_info_from_proc_mounts(sample, Path::new("/var/mnt/holo/share/TV"));
        assert!(!cifs.is_local);
        assert_eq!(cifs.fstype, "cifs");

        let gvfs = parse_mount_info_from_proc_mounts(sample, Path::new("/run/user/1000/gvfs/smb"));
        assert!(!gvfs.is_local);
        assert_eq!(gvfs.fstype, "fuse.gvfsd-fuse");
    }

    #[test]
    fn builds_flatpak_handbrake_args_with_filesystem_grant() {
        let hb = vec![
            "flatpak".to_string(),
            "run".to_string(),
            "--command=HandBrakeCLI".to_string(),
            "fr.handbrake.ghb".to_string(),
        ];
        let args = build_handbrake_args(
            &hb,
            Path::new("/tmp/work/in.mp4"),
            Path::new("/tmp/work/out.mkv"),
            Path::new("/tmp/work"),
            &ConvertConfig::default(),
        );
        let fs_pos = args
            .iter()
            .position(|a| a == "--filesystem=/tmp/work")
            .expect("should inject --filesystem flag");
        let app_pos = args
            .iter()
            .position(|a| a == "fr.handbrake.ghb")
            .expect("app id");
        assert!(fs_pos < app_pos);
        assert!(args.contains(&"x265_10bit".to_string()));
        assert!(args.contains(&"--hdr-dynamic-metadata".to_string()));
        assert!(args.contains(&"--all-audio".to_string()));
        assert!(args.contains(&"--subtitle-burned=none".to_string()));

        // H.264 8-bit MP4 with Film tune & High profile + faststart
        let h264_cfg = ConvertConfig {
            target_codec: TargetCodec::H264,
            bit_depth: BitDepth::Bit8,
            container: ContainerFormat::Mp4,
            rf: 20.0,
            preset: EncoderPreset::Fast,
            tune: EncoderTune::Film,
            profile: EncoderProfile::High,
            audio_mode: AudioMode::Aac192,
            ..ConvertConfig::default()
        };
        let h264_args = build_handbrake_args(
            &hb,
            Path::new("/tmp/work/in.mkv"),
            Path::new("/tmp/work/out.mp4"),
            Path::new("/tmp/work"),
            &h264_cfg,
        );
        assert!(h264_args.contains(&"av_mp4".to_string()));
        assert!(h264_args.contains(&"--optimize".to_string()));
        assert!(h264_args.contains(&"x264".to_string()));
        assert!(h264_args.contains(&"fast".to_string()));
        assert!(h264_args.contains(&"--encoder-tune".to_string()));
        assert!(h264_args.contains(&"film".to_string()));
        assert!(h264_args.contains(&"--encoder-profile".to_string()));
        assert!(h264_args.contains(&"high".to_string()));
        assert!(!h264_args.contains(&"--hdr-dynamic-metadata".to_string()));

        // AV1 10-bit with numeric preset, VQ tune, film-grain synthesis & Opus audio
        let av1_cfg = ConvertConfig {
            target_codec: TargetCodec::Av1,
            bit_depth: BitDepth::Bit10,
            rf: 28.0,
            preset: EncoderPreset::Medium,
            tune: EncoderTune::Vq,
            av1_film_grain: 8,
            audio_mode: AudioMode::Opus128,
            extra_encopts: "enable-overlays=1".to_string(),
            ..ConvertConfig::default()
        };
        let av1_args = build_handbrake_args(
            &hb,
            Path::new("/tmp/work/in.mkv"),
            Path::new("/tmp/work/out.mkv"),
            Path::new("/tmp/work"),
            &av1_cfg,
        );
        assert!(av1_args.contains(&"svt_av1_10bit".to_string()));
        assert!(av1_args.contains(&"6".to_string()));
        assert!(av1_args.contains(&"vq".to_string()));
        assert!(av1_args.contains(&"film-grain=8:enable-overlays=1".to_string()));
        assert!(av1_args.contains(&"opus".to_string()));
        assert!(av1_args.contains(&"--hdr-dynamic-metadata".to_string()));

        // NVIDIA NVENC HEVC 10-bit & AV1 10-bit arg generation
        let nv_hevc_cfg = ConvertConfig {
            backend: EncodeBackend::FfmpegNvenc,
            target_codec: TargetCodec::Hevc,
            bit_depth: BitDepth::Bit10,
            rf: 26.0,
            preset: EncoderPreset::Slow,
            ..ConvertConfig::default()
        };
        let nv_hevc_args = build_ffmpeg_args(
            &["ffmpeg".to_string()],
            Path::new("/tmp/in.mkv"),
            Path::new("/tmp/out.mkv"),
            None,
            &nv_hevc_cfg,
            false,
        );
        assert!(nv_hevc_args.contains(&"hevc_nvenc".to_string()));
        assert!(nv_hevc_args.contains(&"p010le".to_string()));
        assert!(nv_hevc_args.contains(&"p6".to_string()));
        assert!(nv_hevc_args.contains(&"main10".to_string()));
        assert!(nv_hevc_args.contains(&"qres".to_string()));
        assert!(nv_hevc_args.contains(&"-cq".to_string()));
        assert!(nv_hevc_args.contains(&"26".to_string()));

        let nv_av1_cfg = ConvertConfig {
            backend: EncodeBackend::FfmpegNvenc,
            target_codec: TargetCodec::Av1,
            bit_depth: BitDepth::Bit10,
            rf: 30.0,
            preset: EncoderPreset::Medium,
            ..ConvertConfig::default()
        };
        let nv_av1_args = build_ffmpeg_args(
            &["ffmpeg".to_string()],
            Path::new("/tmp/in.mkv"),
            Path::new("/tmp/out.mkv"),
            None,
            &nv_av1_cfg,
            false,
        );
        assert!(nv_av1_args.contains(&"av1_nvenc".to_string()));
        assert!(nv_av1_args.contains(&"p010le".to_string()));
        assert!(nv_av1_args.contains(&"p5".to_string()));
        assert!(nv_av1_args.contains(&"30".to_string()));

        // QualityPreset tests: Archival / General / Streaming
        let mut qcfg = ConvertConfig::default();
        qcfg.apply_quality_preset(QualityPreset::ArchivalMaster);
        assert_eq!(qcfg.bit_depth, BitDepth::Bit10);
        assert_eq!(qcfg.preset, EncoderPreset::Slow);
        assert!((qcfg.rf - 19.0).abs() < 0.01);
        assert_eq!(qcfg.active_quality_preset(), Some(QualityPreset::ArchivalMaster));

        qcfg.apply_quality_preset(QualityPreset::GeneralLibrary);
        assert_eq!(qcfg.bit_depth, BitDepth::Bit10);
        assert_eq!(qcfg.preset, EncoderPreset::Slow);
        assert!((qcfg.rf - 22.0).abs() < 0.01);
        assert_eq!(qcfg.active_quality_preset(), Some(QualityPreset::GeneralLibrary));

        qcfg.apply_quality_preset(QualityPreset::StreamingMobile);
        assert_eq!(qcfg.bit_depth, BitDepth::Bit8);
        assert_eq!(qcfg.preset, EncoderPreset::Medium);
        assert_eq!(qcfg.profile, EncoderProfile::Main);
        assert_eq!(qcfg.container, ContainerFormat::Mp4);
        assert!((qcfg.rf - 27.0).abs() < 0.01);
        assert_eq!(qcfg.active_quality_preset(), Some(QualityPreset::StreamingMobile));

        // VP9 + 1080p scale + 30fps cap in FFmpeg
        let vp9_cfg = ConvertConfig {
            backend: EncodeBackend::FfmpegCpu,
            target_codec: TargetCodec::Vp9,
            container: ContainerFormat::Webm,
            max_resolution: MaxResolution::Fhd1080,
            frame_rate_cap: FrameRateCap::Fps30,
            rf: 30.0,
            ..ConvertConfig::default()
        };
        let vp9_args = build_ffmpeg_args(
            &["ffmpeg".to_string()],
            Path::new("/tmp/in.mkv"),
            Path::new("/tmp/out.webm"),
            None,
            &vp9_cfg,
            false,
        );
        assert!(vp9_args.contains(&"libvpx-vp9".to_string()));
        assert!(vp9_args.contains(&"-fpsmax".to_string()));
        assert!(vp9_args.contains(&"30".to_string()));
        assert!(vp9_args.iter().any(|a| a.contains("scale='min(1920,iw)'")));

        // ProRes HQ in HandBrakeCLI
        let prores_cfg = ConvertConfig {
            backend: EncodeBackend::HandBrakeCpu,
            target_codec: TargetCodec::ProRes,
            prores_profile: ProResProfile::Hq,
            ..ConvertConfig::default()
        };
        let prores_args = build_handbrake_args(
            &hb,
            Path::new("/tmp/in.mkv"),
            Path::new("/tmp/out.mkv"),
            Path::new("/tmp"),
            &prores_cfg,
        );
        assert!(prores_args.contains(&"ff_prores".to_string()));
        assert!(prores_args.contains(&"hq".to_string()));
    }

    #[test]
    fn filters_benign_null_muxer_dts_warnings_but_catches_real_decode_errors() {
        let benign = "[null @ 0x5578c9fdbcc0] Application provided invalid, non monotonically increasing dts to muxer in stream 0: 2 >= 2\n[null @ 0x5578c9fdbcc0] Application provided invalid, non monotonically increasing dts to muxer in stream 0: 5 >= 5\n";
        assert!(filter_real_decode_errors(benign).is_empty());

        let real = "[null @ 0x5578c9fdbcc0] Application provided invalid, non monotonically increasing dts to muxer in stream 0: 2 >= 2\n[hevc @ 0x5578c9fdb000] CABAC_MAX_BIN : 7\n";
        let filtered = filter_real_decode_errors(real);
        assert!(filtered.contains("[hevc @"));
    }

    #[test]
    fn real_handbrake_convert_and_deep_verify_end_to_end() {
        let tools = ToolChain::detect();
        let (Some(hb_cmd), Some(ffprobe_cmd), Some(ffmpeg_cmd)) =
            (&tools.handbrake, &tools.ffprobe, &tools.ffmpeg)
        else {
            // Skip cleanly on environments without HandBrake/ffmpeg installed.
            return;
        };

        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        let base = PathBuf::from(home)
            .join(".cache")
            .join("ribbonmux")
            .join(format!("e2e_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let src_mp4 = base.join("sample_h264.mp4");
        let work_dir = base.clone();
        let log_path = work_dir.join("hb.log");

        // Synthesize a 3s high-bitrate H.264 + AAC test video via ffmpeg
        let (ff_prog, ff_prefix) = ffmpeg_cmd.split_first().unwrap();
        let gen_status = Command::new(ff_prog)
            .args(ff_prefix)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=3",
                "-c:v",
                "libx264",
                "-b:v",
                "4000k",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
            ])
            .arg(&src_mp4)
            .status()
            .expect("spawn ffmpeg");
        assert!(gen_status.success(), "ffmpeg failed generating sample h264 video");

        let orig_probe = ffprobe_file(ffprobe_cmd, &src_mp4).expect("probe original");
        assert_eq!(orig_probe.video_codec, "h264");
        assert_eq!(orig_probe.audio_streams, 1);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let active_child = Arc::new(Mutex::new(None));

        // Verify all three encoding mediums (H.264 + Film tune, HEVC 10-bit, AV1 10-bit + film-grain) end-to-end!
        for (codec, depth, rf, tune, grain, expected_check) in [
            (
                TargetCodec::H264,
                BitDepth::Bit8,
                24.0,
                EncoderTune::Film,
                0u8,
                "codec=h264",
            ),
            (
                TargetCodec::Hevc,
                BitDepth::Bit10,
                26.0,
                EncoderTune::None,
                0u8,
                "codec=hevc",
            ),
            (
                TargetCodec::Av1,
                BitDepth::Bit10,
                34.0,
                EncoderTune::Vq,
                4u8,
                "codec=av1",
            ),
        ] {
            let staged_out = work_dir.join(format!("out_{}.mkv", codec.ffprobe_codec_name()));
            let cfg = ConvertConfig {
                target_codec: codec,
                bit_depth: depth,
                rf,
                preset: EncoderPreset::Fast,
                tune,
                av1_film_grain: grain,
                original_policy: OriginalPolicy::KeepOriginal,
                verify_mode: VerifyMode::DeepDecode,
                min_savings_pct: 5.0,
                ..ConvertConfig::default()
            };

            let full_cmd = build_handbrake_args(hb_cmd, &src_mp4, &staged_out, &work_dir, &cfg);
            let rc = run_handbrake_with_progress(
                &full_cmd,
                &log_path,
                &stop_flag,
                &active_child,
                |_| {},
            )
            .expect("run HandBrakeCLI");
            assert_eq!(
                rc,
                0,
                "HandBrakeCLI failed for {}; see {}",
                codec.label(),
                log_path.display()
            );

            let (verdict, out_probe_opt) = verify_output(
                &tools,
                &orig_probe,
                &staged_out,
                codec,
                cfg.subtitle_mode,
                cfg.min_savings_pct,
                VerifyMode::DeepDecode,
            );
            match verdict {
                VerifyOutcome::Passed {
                    checks,
                    savings_pct_tenths,
                } => {
                    assert!(
                        checks.iter().any(|c| c == expected_check),
                        "missing {expected_check} in {checks:?}"
                    );
                    assert!(checks.iter().any(|c| c == "decode=full-ok"));
                    assert!(
                        savings_pct_tenths > 50,
                        "expected >5% savings for {}, got {savings_pct_tenths}",
                        codec.label()
                    );
                }
                other => panic!("Expected Passed verification for {}, got: {other:?}", codec.label()),
            }
            let out_probe = out_probe_opt.expect("out probe");
            assert!(out_probe.size_bytes < orig_probe.size_bytes);
        }

        // Corrupt file MUST fail verification so originals are NEVER deleted on bad output
        let corrupt = work_dir.join("corrupt.mkv");
        fs::write(&corrupt, b"not a valid mkv bitstream at all").unwrap();
        let (bad_verdict, _) = verify_output(
            &tools,
            &orig_probe,
            &corrupt,
            TargetCodec::Hevc,
            SubtitleMode::CopyAll,
            5.0,
            VerifyMode::DeepDecode,
        );
        assert!(
            matches!(bad_verdict, VerifyOutcome::Failed { .. }),
            "corrupt file must fail verification: {bad_verdict:?}"
        );

        // Safe finalize in DeleteAfterVerify mode places .mkv and removes original .mp4
        let hevc_out = work_dir.join("out_hevc.mkv");
        let (final_path, deleted) = safe_finalize_output(
            &src_mp4,
            &hevc_out,
            ContainerFormat::Mkv,
            OriginalPolicy::DeleteAfterVerify,
        )
        .expect("finalize");
        assert!(deleted);
        assert!(!src_mp4.exists());
        assert!(final_path.exists());
        assert_eq!(
            ffprobe_file(ffprobe_cmd, &final_path).unwrap().video_codec,
            "hevc"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn real_ffmpeg_cpu_and_rx9070_vaapi_end_to_end() {
        let tools = ToolChain::detect();
        let (Some(ffprobe_cmd), Some(ffmpeg_cmd)) = (&tools.ffprobe, &tools.ffmpeg) else {
            return;
        };

        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        let base = PathBuf::from(home)
            .join(".cache")
            .join("ribbonmux")
            .join(format!("e2e_ffmpeg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let src_mp4 = base.join("sample_h264.mp4");
        let log_path = base.join("ffmpeg.log");

        // Synthesize a 3s high-bitrate 720p H.264 + AAC video
        let (ff_prog, ff_prefix) = ffmpeg_cmd.split_first().unwrap();
        let gen_status = Command::new(ff_prog)
            .args(ff_prefix)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=30:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=3",
                "-c:v",
                "libx264",
                "-b:v",
                "8000k",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
            ])
            .arg(&src_mp4)
            .status()
            .expect("spawn ffmpeg");
        assert!(gen_status.success(), "ffmpeg sample generation failed");

        let orig_probe = ffprobe_file(ffprobe_cmd, &src_mp4).expect("probe sample");
        let stop_flag = Arc::new(AtomicBool::new(false));
        let active_child = Arc::new(Mutex::new(None));

        // 1) FFmpeg CPU (libx265 10-bit)
        let cpu_out = base.join("cpu_hevc.mkv");
        let cpu_cfg = ConvertConfig {
            backend: EncodeBackend::FfmpegCpu,
            target_codec: TargetCodec::Hevc,
            bit_depth: BitDepth::Bit10,
            rf: 26.0,
            preset: EncoderPreset::Fast,
            min_savings_pct: 5.0,
            ..ConvertConfig::default()
        };
        let cpu_cmd = build_ffmpeg_args(ffmpeg_cmd, &src_mp4, &cpu_out, None, &cpu_cfg, true);
        let rc = run_ffmpeg_with_progress(
            &cpu_cmd,
            orig_probe.duration_secs,
            &log_path,
            &stop_flag,
            &active_child,
            |_| {},
        )
        .expect("run ffmpeg cpu");
        assert_eq!(rc, 0, "ffmpeg CPU failed; see {}", log_path.display());
        let (verdict, _) = verify_output(
            &tools,
            &orig_probe,
            &cpu_out,
            TargetCodec::Hevc,
            SubtitleMode::CopyAll,
            5.0,
            VerifyMode::DeepDecode,
        );
        assert!(
            matches!(verdict, VerifyOutcome::Passed { .. }),
            "FFmpeg CPU HEVC failed verification: {verdict:?}"
        );

        // 2) FFmpeg GPU (RX 9070 XT VAAPI) — H.264, HEVC 10-bit, AND AV1 10-bit!
        if let Some(ref dev) = tools.vaapi_device {
            for (codec, depth, q, expected_check) in [
                (TargetCodec::H264, BitDepth::Bit8, 28.0, "codec=h264"),
                (TargetCodec::Hevc, BitDepth::Bit10, 30.0, "codec=hevc"),
                (TargetCodec::Av1, BitDepth::Bit10, 140.0, "codec=av1"),
            ] {
                let gpu_out = base.join(format!("gpu_{}.mkv", codec.ffprobe_codec_name()));
                let gpu_cfg = ConvertConfig {
                    backend: EncodeBackend::FfmpegVaapi,
                    target_codec: codec,
                    bit_depth: depth,
                    rf: q,
                    min_savings_pct: 5.0,
                    ..ConvertConfig::default()
                };
                let gpu_cmd =
                    build_ffmpeg_args(ffmpeg_cmd, &src_mp4, &gpu_out, Some(dev), &gpu_cfg, true);
                let rc = run_ffmpeg_with_progress(
                    &gpu_cmd,
                    orig_probe.duration_secs,
                    &log_path,
                    &stop_flag,
                    &active_child,
                    |_| {},
                )
                .expect("run ffmpeg vaapi");
                assert_eq!(
                    rc,
                    0,
                    "ffmpeg VAAPI failed for {}; see {}",
                    codec.label(),
                    log_path.display()
                );

                let (verdict, out_probe_opt) = verify_output(
                    &tools,
                    &orig_probe,
                    &gpu_out,
                    codec,
                    SubtitleMode::CopyAll,
                    5.0,
                    VerifyMode::DeepDecode,
                );
                match verdict {
                    VerifyOutcome::Passed { checks, .. } => {
                        assert!(checks.iter().any(|c| c == expected_check));
                        assert!(checks.iter().any(|c| c == "decode=full-ok"));
                    }
                    other => panic!("VAAPI {} verification failed: {other:?}", codec.label()),
                }
                assert!(out_probe_opt.unwrap().size_bytes < orig_probe.size_bytes);
            }
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn real_multi_audio_and_multi_subtitle_preserved() {
        let tools = ToolChain::detect();
        let (Some(hb_cmd), Some(ffprobe_cmd), Some(ffmpeg_cmd)) =
            (&tools.handbrake, &tools.ffprobe, &tools.ffmpeg)
        else {
            return;
        };

        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        let base = PathBuf::from(home)
            .join(".cache")
            .join("ribbonmux")
            .join(format!("e2e_multitrack_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let sub_en = base.join("en.srt");
        let sub_jp = base.join("jp.srt");
        fs::write(&sub_en, "1\n00:00:00,200 --> 00:00:02,500\nHello English\n").unwrap();
        fs::write(&sub_jp, "1\n00:00:00,200 --> 00:00:02,500\nKonnichiwa\n").unwrap();

        let src_mkv = base.join("multitrack_src.mkv");
        let log_path = base.join("multitrack.log");

        // Build a real MKV with 1 H.264 video + 2 audio tracks (eng, jpn) + 2 subtitle tracks (eng, jpn)
        let (ff_prog, ff_prefix) = ffmpeg_cmd.split_first().unwrap();
        let gen_status = Command::new(ff_prog)
            .args(ff_prefix)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:duration=3",
                "-i",
            ])
            .arg(&sub_en)
            .arg("-i")
            .arg(&sub_jp)
            .args([
                "-map",
                "0:v:0",
                "-map",
                "1:a:0",
                "-map",
                "2:a:0",
                "-map",
                "3:s:0",
                "-map",
                "4:s:0",
                "-c:v",
                "libx264",
                "-b:v",
                "5000k",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-c:s",
                "srt",
                "-metadata:s:a:0",
                "language=eng",
                "-metadata:s:a:1",
                "language=jpn",
                "-metadata:s:s:0",
                "language=eng",
                "-metadata:s:s:1",
                "language=jpn",
            ])
            .arg(&src_mkv)
            .status()
            .expect("spawn ffmpeg multitrack");
        assert!(gen_status.success(), "failed generating multitrack MKV");

        let orig = ffprobe_file(ffprobe_cmd, &src_mkv).expect("probe multitrack src");
        assert_eq!(orig.audio_streams, 2);
        assert_eq!(orig.subtitle_streams, 2);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let active_child = Arc::new(Mutex::new(None));

        // 1) HandBrakeCLI preserves BOTH audio tracks and BOTH subtitle tracks
        let hb_out = base.join("hb_out.mkv");
        let hb_cfg = ConvertConfig {
            backend: EncodeBackend::HandBrakeCpu,
            target_codec: TargetCodec::Hevc,
            rf: 26.0,
            preset: EncoderPreset::Fast,
            min_savings_pct: 5.0,
            ..ConvertConfig::default()
        };
        let hb_args = build_handbrake_args(hb_cmd, &src_mkv, &hb_out, &base, &hb_cfg);
        let rc = run_handbrake_with_progress(&hb_args, &log_path, &stop_flag, &active_child, |_| {})
            .expect("run hb");
        assert_eq!(rc, 0);
        let (verdict, hb_probe) = verify_output(
            &tools,
            &orig,
            &hb_out,
            TargetCodec::Hevc,
            SubtitleMode::CopyAll,
            5.0,
            VerifyMode::StandardProbe,
        );
        match verdict {
            VerifyOutcome::Passed { checks, .. } => {
                assert!(checks.iter().any(|c| c == "audio=2"), "checks: {checks:?}");
                assert!(checks.iter().any(|c| c == "subs=2"), "checks: {checks:?}");
            }
            other => panic!("HandBrake multitrack verify failed: {other:?}"),
        }
        let hb_probe = hb_probe.unwrap();
        assert_eq!(hb_probe.audio_streams, 2);
        assert_eq!(hb_probe.subtitle_streams, 2);

        // 2) FFmpeg RX 9070 XT VAAPI preserves BOTH audio tracks and BOTH subtitle tracks
        if let Some(ref dev) = tools.vaapi_device {
            let gpu_out = base.join("gpu_out.mkv");
            let gpu_cfg = ConvertConfig {
                backend: EncodeBackend::FfmpegVaapi,
                target_codec: TargetCodec::Av1,
                bit_depth: BitDepth::Bit10,
                rf: 140.0,
                min_savings_pct: 5.0,
                ..ConvertConfig::default()
            };
            let gpu_args =
                build_ffmpeg_args(ffmpeg_cmd, &src_mkv, &gpu_out, Some(dev), &gpu_cfg, true);
            let rc = run_ffmpeg_with_progress(
                &gpu_args,
                orig.duration_secs,
                &log_path,
                &stop_flag,
                &active_child,
                |_| {},
            )
            .expect("run vaapi");
            assert_eq!(rc, 0);
            let (verdict, gpu_probe) = verify_output(
                &tools,
                &orig,
                &gpu_out,
                TargetCodec::Av1,
                SubtitleMode::CopyAll,
                5.0,
                VerifyMode::StandardProbe,
            );
            match verdict {
                VerifyOutcome::Passed { checks, .. } => {
                    assert!(checks.iter().any(|c| c == "audio=2"), "checks: {checks:?}");
                    assert!(checks.iter().any(|c| c == "subs=2"), "checks: {checks:?}");
                }
                other => panic!("VAAPI multitrack verify failed: {other:?}"),
            }
            let gpu_probe = gpu_probe.unwrap();
            assert_eq!(gpu_probe.audio_streams, 2);
            assert_eq!(gpu_probe.subtitle_streams, 2);
        }

        // 3) Dropping subtitles MUST fail verification when CopyAll is expected!
        let dropped_out = base.join("dropped_subs.mkv");
        let drop_cfg = ConvertConfig {
            backend: EncodeBackend::FfmpegCpu,
            target_codec: TargetCodec::Hevc,
            rf: 26.0,
            preset: EncoderPreset::Fast,
            subtitle_mode: SubtitleMode::Drop,
            ..ConvertConfig::default()
        };
        let drop_args = build_ffmpeg_args(ffmpeg_cmd, &src_mkv, &dropped_out, None, &drop_cfg, true);
        let rc = run_ffmpeg_with_progress(
            &drop_args,
            orig.duration_secs,
            &log_path,
            &stop_flag,
            &active_child,
            |_| {},
        )
        .expect("run drop");
        assert_eq!(rc, 0);
        let (bad_sub, _) = verify_output(
            &tools,
            &orig,
            &dropped_out,
            TargetCodec::Hevc,
            SubtitleMode::CopyAll,
            5.0,
            VerifyMode::StandardProbe,
        );
        assert!(
            matches!(bad_sub, VerifyOutcome::Failed { ref reason } if reason.contains("Subtitle tracks lost")),
            "expected subtitle loss failure, got: {bad_sub:?}"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
