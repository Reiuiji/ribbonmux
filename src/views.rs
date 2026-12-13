//! Declarative Rune + `rune-kit` UI views for HEVC Migrator (sidebar configuration,
//! KPI summary cards, queue list, before/after savings report, logs, and delete confirmation modal).

use rune::tok::{self, radius, space, type_};
use rune::{
    Color, ColorScheme, Cursor, Cx, El, FileDialogOptions, ScrollSpec, TextStyle, Tx, col, el,
    row, spacer, text,
};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Callout, CalloutVariant, Checkbox, ControlSize,
    Divider, Kit, Progress, SegmentedControl, Slider, Switch, TextInput,
};

use crate::media::{
    AudioMode, BitDepth, ContainerFormat, EncodeBackend, EncoderPreset, FrameRateCap,
    MaxResolution, OriginalPolicy, ProResProfile, QualityPreset, StagingMode, SubtitleMode,
    TargetCodec, VerifyMode, build_encode_preview, format_bytes, format_bytes_signed,
    format_duration,
};
use crate::state::{
    ActiveJob, ActiveTab, AppState, EncodingSubTab, ItemStatus, MediaItem, TreeRow,
};

const SPACE_4: f32 = 16.0;
const SPACE_5: f32 = 20.0;
const CAPTION_FONT: TextStyle = TextStyle::new(11.5, 400.0);
const MONO_FONT: TextStyle = TextStyle::new(12.0, 400.0).mono();
const KPI_VALUE_FONT: TextStyle = TextStyle::new(22.0, 600.0);

#[derive(Clone, Copy)]
struct Palette {
    t: tok::Theme,
    accent: Color,
    success: Color,
    warning: Color,
    danger: Color,
    hair: f32,
}

pub fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    let dark = match s.appearance {
        ColorScheme::System => cx.system_dark(),
        ColorScheme::Light => false,
        ColorScheme::Dark => true,
    };
    let t = tok::theme(dark);
    let accent = if dark {
        Color::p3(0.32, 0.56, 0.98)
    } else {
        Color::p3(0.15, 0.42, 0.88)
    };
    let mut kit = Kit::neutral(dark);
    kit.c.bg_accent = accent;
    kit.c.border_focus = accent;

    let pal = Palette {
        t,
        accent,
        success: kit.c.success.fg,
        warning: kit.c.warning.fg,
        danger: kit.c.danger.fg,
        hair: 1.0 / cx.env().scale.max(1.0),
    };

    let main_split = row()
        .key("root-split")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(t.bg)
        .child(sidebar(s, &kit, pal))
        .child(detail_pane(s, &kit, pal));

    let body = col()
        .key("root-frame")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(main_split)
        .child(bottom_status_bar(s, &kit, pal));

    let mut root = el()
        .key("root-stack")
        .w_full()
        .h_full()
        .child(body)
        .on_drop_hover(|s: &mut AppState, over, _| s.drop_hover = over)
        .on_drop_files(|s: &mut AppState, paths, _| {
            s.drop_hover = false;
            if let Some(first) = paths.first() {
                s.set_target_dir(first.clone());
                s.start_analyze();
            }
        });

    if s.confirm_delete_modal {
        root = root.child(confirm_delete_modal(s, &kit, pal));
    }

    root
}

fn sidebar(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let backend = s.config.backend;
    let backend_ready = s.tools.supports_backend(backend);
    let target_codec = s.config.target_codec;
    let status_badge_text = match (backend, backend_ready) {
        (EncodeBackend::FfmpegVaapi, true) => "VAAPI OK",
        (EncodeBackend::FfmpegVaapi, false) => "No VAAPI",
        (EncodeBackend::FfmpegNvenc, true) => "NVENC OK",
        (EncodeBackend::FfmpegNvenc, false) => "No NVENC",
        (EncodeBackend::FfmpegCpu, true) => "FFmpeg OK",
        (EncodeBackend::FfmpegCpu, false) => "No FFmpeg",
        (EncodeBackend::HandBrakeCpu, true) => "HB Ready",
        (EncodeBackend::HandBrakeCpu, false) => "No HB",
    };
    let header = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    col()
                        .gap(2.0)
                        .child(text("RibbonMux").font(type_::TITLE).color(pal.t.text))
                        .child(
                            text(format!(
                                "{} · {}",
                                s.config.encoder_detail(),
                                s.config.container.label()
                            ))
                            .font(CAPTION_FONT)
                            .color(pal.t.text_secondary),
                        ),
                )
                .child(
                    Badge::new(status_badge_text)
                        .variant(if backend_ready {
                            BadgeVariant::Success
                        } else {
                            BadgeVariant::Danger
                        })
                        .build(kit),
                ),
        )
        .child(Divider::horizontal().build(kit));

    let busy = s.is_busy();

    // Target directory controls
    let dir_section = col()
        .w_full()
        .gap(space::S2)
        .child(text("Media Directory").font(type_::LABEL).color(pal.t.text))
        .child(
            TextInput::new(&s.target_input)
                .placeholder("/path/to/media or smb://...")
                .width(None)
                .on_edit(|s: &mut AppState| &mut s.target_input)
                .build(kit)
                .key("target-dir-input"),
        )
        .child(
            row()
                .w_full()
                .gap(space::S2)
                .child(
                    Button::new("Browse...")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .disabled(busy)
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            let options = FileDialogOptions {
                                title: "Select Media Directory to Analyze".into(),
                                directory: s.resolved_root.clone(),
                                ..Default::default()
                            };
                            tx.open_folder(options, |s: &mut AppState, result, _| match result {
                                Ok(Some(folder)) => {
                                    s.set_target_dir(folder);
                                    s.start_analyze();
                                }
                                Ok(None) => {}
                                Err(e) => s.set_banner(true, format!("Folder dialog error: {e}")),
                            });
                        })
                        .build(kit)
                        .grow(1.0)
                        .key("browse-dir-btn"),
                )
                .child(
                    Button::new(if busy { "Working..." } else { "Analyze" })
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Regular)
                        .disabled(busy)
                        .on_press(|s: &mut AppState| s.start_analyze())
                        .build(kit)
                        .grow(1.0)
                        .key("analyze-btn"),
                ),
        );

    // Encoder Backend (HandBrake CPU, FFmpeg CPU, AMD/Intel VAAPI GPU, NVIDIA NVENC GPU)
    let backend_idx = match backend {
        EncodeBackend::HandBrakeCpu => 0,
        EncodeBackend::FfmpegCpu => 1,
        EncodeBackend::FfmpegVaapi => 2,
        EncodeBackend::FfmpegNvenc => 3,
    };
    let backend_section = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Encoder Engine").font(type_::LABEL).color(pal.t.text))
                .child(
                    text(if backend.is_gpu() {
                        s.tools.gpu_label_for(backend)
                    } else {
                        backend.long_label().to_string()
                    })
                    .truncate()
                    .font(CAPTION_FONT)
                    .color(if backend.is_gpu() {
                        if backend_ready {
                            pal.success
                        } else {
                            pal.danger
                        }
                    } else {
                        pal.accent
                    }),
                ),
        )
        .child(
            SegmentedControl::new(
                &[
                    EncodeBackend::HandBrakeCpu.label(),
                    EncodeBackend::FfmpegCpu.label(),
                    EncodeBackend::FfmpegVaapi.label(),
                    EncodeBackend::FfmpegNvenc.label(),
                ],
                Some(backend_idx),
            )
            .width(None)
            .on_pick(|s: &mut AppState, idx, _| {
                s.set_backend(match idx {
                    1 => EncodeBackend::FfmpegCpu,
                    2 => EncodeBackend::FfmpegVaapi,
                    3 => EncodeBackend::FfmpegNvenc,
                    _ => EncodeBackend::HandBrakeCpu,
                });
            })
            .build(kit)
            .key("backend-segment"),
        );

    // Quick HandBrake-style Quality Preset in sidebar (Archival / General / Streaming)
    let active_preset = s.config.active_quality_preset();
    let preset_profile_idx = active_preset.and_then(|p| {
        QualityPreset::ALL.iter().position(|&cand| cand == p)
    });
    let quick_profile_section = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Quality Profile").font(type_::LABEL).color(pal.t.text))
                .child(
                    text(
                        active_preset
                            .map(QualityPreset::short_label)
                            .unwrap_or("Custom"),
                    )
                    .font(CAPTION_FONT)
                    .color(if active_preset.is_some() {
                        pal.accent
                    } else {
                        pal.t.text_secondary
                    }),
                ),
        )
        .child(
            SegmentedControl::new(
                &["Archival", "General", "Streaming"],
                preset_profile_idx,
            )
            .width(None)
            .on_pick(|s: &mut AppState, idx, _| {
                if let Some(&preset) = QualityPreset::ALL.get(idx) {
                    s.apply_quality_preset(preset);
                }
            })
            .build(kit)
            .key("sidebar-profile-segment"),
        );

    // Encoding codec / medium (quick 3-way in sidebar; all 5 codecs in Encoding Options)
    let codec_idx = match target_codec {
        TargetCodec::H264 => Some(0),
        TargetCodec::Hevc => Some(1),
        TargetCodec::Av1 => Some(2),
        TargetCodec::Vp9 | TargetCodec::ProRes => None,
    };
    let codec_section = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Encoding Medium").font(type_::LABEL).color(pal.t.text))
                .child(
                    text(s.config.encoder_detail())
                        .font(CAPTION_FONT)
                        .color(pal.accent),
                ),
        )
        .child(
            SegmentedControl::new(&["H.264", "HEVC", "AV1"], codec_idx)
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    s.set_target_codec(match idx {
                        0 => TargetCodec::H264,
                        2 => TargetCodec::Av1,
                        _ => TargetCodec::Hevc,
                    });
                })
                .build(kit)
                .key("codec-segment"),
        )
        .child(
            text(match (backend, target_codec) {
                (EncodeBackend::FfmpegVaapi, TargetCodec::H264) => {
                    "VAAPI GPU H.264 (8-bit nv12) — ultra-fast AMD/Intel hardware encode."
                }
                (EncodeBackend::FfmpegVaapi, TargetCodec::Hevc) => {
                    "VAAPI GPU HEVC (10-bit Main10 p010) — blazing fast AMD/Intel hardware encode."
                }
                (EncodeBackend::FfmpegVaapi, TargetCodec::Av1) => {
                    "VAAPI GPU AV1 (10-bit p010) — ultra-fast AMD/Intel hardware AV1."
                }
                (EncodeBackend::FfmpegNvenc, TargetCodec::H264) => {
                    "NVIDIA NVENC H.264 (8-bit, VBR CQ + Spatial AQ)."
                }
                (EncodeBackend::FfmpegNvenc, TargetCodec::Hevc) => {
                    "NVIDIA NVENC HEVC (10-bit Main10, VBR CQ + Spatial AQ)."
                }
                (EncodeBackend::FfmpegNvenc, TargetCodec::Av1) => {
                    "NVIDIA NVENC AV1 (10-bit, RTX 40/50 series, VBR CQ + Spatial AQ)."
                }
                (_, TargetCodec::H264) => "Universal playback compatibility (x264 8-bit).",
                (_, TargetCodec::Hevc) => "Strong compression & wide modern support (x265 10-bit).",
                (_, TargetCodec::Av1) => "Maximum space savings & HDR support (SVT-AV1 10-bit).",
                (_, TargetCodec::Vp9) => "Open web/YouTube codec (VP9 8/10-bit).",
                (_, TargetCodec::ProRes) => "Editing master intermediate (ProRes 10-bit 4:2:2).",
            })
            .w_full()
            .wrap()
            .font(CAPTION_FONT)
            .color(pal.t.text_secondary),
        );

    // Original file policy (Keep vs Delete)
    let policy_idx = match s.config.original_policy {
        OriginalPolicy::KeepOriginal => 0,
        OriginalPolicy::DeleteAfterVerify => 1,
    };
    let mut policy_section = col()
        .w_full()
        .gap(space::S2)
        .child(text("Original File Handling").font(type_::LABEL).color(pal.t.text))
        .child(
            SegmentedControl::new(&["Keep Old", "Delete Verified"], Some(policy_idx))
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    s.set_original_policy(if idx == 1 {
                        OriginalPolicy::DeleteAfterVerify
                    } else {
                        OriginalPolicy::KeepOriginal
                    });
                })
                .build(kit)
                .key("policy-segment"),
        );

    if s.config.original_policy == OriginalPolicy::DeleteAfterVerify {
        policy_section = policy_section.child(
            text("Deletes original only after verification passes & copy size matches.")
                .w_full()
                .wrap()
                .font(CAPTION_FONT)
                .color(pal.warning),
        );
    } else {
        policy_section = policy_section.child(
            text("Keeps original intact (.hevc_bak for same-name .mkv files).")
                .w_full()
                .wrap()
                .font(CAPTION_FONT)
                .color(pal.t.text_secondary),
        );
    }

    // Staging / In-Place I/O mode
    let staging_idx = match s.config.staging_mode {
        StagingMode::Auto => 0,
        StagingMode::InPlace => 1,
        StagingMode::LocalCache => 2,
    };
    let eff_in_place = s.effective_in_place_for_root();
    let mount_fs = s
        .resolved_mount
        .as_ref()
        .map(|m| m.fstype.as_str())
        .unwrap_or("local");
    let staging_hint = match s.config.staging_mode {
        StagingMode::Auto if eff_in_place => {
            format!("Auto -> In-Place ({mount_fs}): zero staging copy, instant swap.")
        }
        StagingMode::Auto => {
            format!("Auto -> Local Cache ({mount_fs}): stages locally first for network safety.")
        }
        StagingMode::InPlace => {
            format!("Direct In-Place ({mount_fs}): skips copy to ~/.cache, encodes beside source.")
        }
        StagingMode::LocalCache => {
            "Local Cache: always stages input/output in ~/.cache before swapping.".to_string()
        }
    };
    let staging_section = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Conversion I/O").font(type_::LABEL).color(pal.t.text))
                .child(
                    text(if eff_in_place { "In-Place" } else { "Staged" })
                        .font(CAPTION_FONT)
                        .color(if eff_in_place {
                            pal.success
                        } else {
                            pal.t.text_secondary
                        }),
                ),
        )
        .child(
            SegmentedControl::new(&["Auto", "In-Place", "Cache"], Some(staging_idx))
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    s.set_staging_mode(match idx {
                        1 => StagingMode::InPlace,
                        2 => StagingMode::LocalCache,
                        _ => StagingMode::Auto,
                    });
                })
                .build(kit)
                .key("staging-segment"),
        )
        .child(
            text(staging_hint)
                .w_full()
                .wrap()
                .font(CAPTION_FONT)
                .color(pal.t.text_secondary),
        );

    // Verification mode
    let verify_idx = match s.config.verify_mode {
        VerifyMode::StandardProbe => 0,
        VerifyMode::DeepDecode => 1,
    };
    let verify_section = col()
        .w_full()
        .gap(space::S2)
        .child(text("Post-Encode Verification").font(type_::LABEL).color(pal.t.text))
        .child(
            SegmentedControl::new(&["ffprobe", "Deep Decode"], Some(verify_idx))
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    s.set_verify_mode(if idx == 1 {
                        VerifyMode::DeepDecode
                    } else {
                        VerifyMode::StandardProbe
                    });
                })
                .build(kit)
                .key("verify-segment"),
        )
        .child(
            text(match s.config.verify_mode {
                VerifyMode::StandardProbe => format!(
                    "Checks {} stream, duration match, and audio tracks.",
                    target_codec.label()
                ),
                VerifyMode::DeepDecode => {
                    "Runs ffprobe + ffmpeg frame decode check before any delete.".to_string()
                }
            })
            .w_full()
            .wrap()
            .font(CAPTION_FONT)
            .color(pal.t.text_secondary),
        );

    // Quality (adapts scale for HandBrake RF, FFmpeg CRF, VAAPI QP, and VAAPI AV1 GQ)
    let q_metric = s.config.quality_metric_label();
    let rf_choices = s.config.quality_choices();
    let rf_labels: Vec<String> = rf_choices.iter().map(|v| format!("{v:.0}")).collect();
    let rf_idx = rf_choices
        .iter()
        .position(|&v| (v - s.config.rf).abs() < 0.5);
    let quality_section = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text(format!("Quality ({q_metric} {:.0})", s.config.rf))
                        .font(type_::LABEL)
                        .color(pal.t.text),
                )
                .child(
                    text("lower = sharper")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                ),
        )
        .child(
            SegmentedControl::new(&rf_labels, rf_idx)
                .width(None)
                .on_pick(move |s: &mut AppState, idx, _| {
                    let choices = s.config.quality_choices();
                    if let Some(&q) = choices.get(idx) {
                        s.set_rf_and_persist(q);
                    }
                })
                .build(kit)
                .key("rf-segment"),
        );

    // Preset (quick 3-way in sidebar; full 6-way granularity in Encoding tab)
    let preset_idx = match s.config.preset {
        EncoderPreset::VeryFast | EncoderPreset::Faster | EncoderPreset::Fast => 0,
        EncoderPreset::Medium => 1,
        EncoderPreset::Slow | EncoderPreset::Slower => 2,
    };
    let preset_labels = s.config.quick_preset_labels();
    let preset_section = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text(if backend == EncodeBackend::FfmpegNvenc {
                        "NVENC Preset".to_string()
                    } else {
                        format!("{} Preset", target_codec.label())
                    })
                    .font(type_::LABEL)
                    .color(pal.t.text),
                )
                .child(
                    text(s.config.preset_summary())
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                ),
        )
        .child(
            SegmentedControl::new(&preset_labels, Some(preset_idx))
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    s.set_preset(match idx {
                        0 => EncoderPreset::Fast,
                        2 => {
                            if s.config.backend == EncodeBackend::FfmpegNvenc {
                                EncoderPreset::Slower
                            } else {
                                EncoderPreset::Slow
                            }
                        }
                        _ => EncoderPreset::Medium,
                    });
                })
                .build(kit)
                .key("preset-segment"),
        );

    // Minimum savings threshold
    let min_sav_choices: &[f32] = &[0.0, 5.0, 10.0, 20.0];
    let min_sav_idx = min_sav_choices
        .iter()
        .position(|&v| (v - s.config.min_savings_pct).abs() < 0.5)
        .unwrap_or(2);
    let savings_guard_section = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Min Savings Guard").font(type_::LABEL).color(pal.t.text))
                .child(
                    text("keep orig below")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                ),
        )
        .child(
            SegmentedControl::new(&["0%", "5%", "10%", "20%"], Some(min_sav_idx))
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    let pct = match idx {
                        0 => 0.0,
                        1 => 5.0,
                        3 => 20.0,
                        _ => 10.0,
                    };
                    s.set_min_savings(pct);
                })
                .build(kit)
                .key("min-savings-segment"),
        );

    // Switches
    let toggles_section = col()
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Auto-Crop Black Bars").font(type_::BODY).color(pal.t.text))
                .child(
                    Switch::new(s.config.auto_crop)
                        .label("Auto-Crop")
                        .hide_label()
                        .on_toggle(|s: &mut AppState| s.toggle_auto_crop())
                        .build(kit)
                        .key("autocrop-switch"),
                ),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text(format!("Include Already {}", target_codec.label()))
                        .font(type_::BODY)
                        .color(pal.t.text),
                )
                .child(
                    Switch::new(s.config.force_reencode)
                        .label("Force Re-encode")
                        .hide_label()
                        .on_toggle(|s: &mut AppState| s.toggle_force_reencode())
                        .build(kit)
                        .key("force-switch"),
                ),
        );

    let mut scroll_body = col()
        .w_full()
        .gap(SPACE_4)
        .child(dir_section)
        .child(Divider::horizontal().build(kit))
        .child(backend_section)
        .child(codec_section)
        .child(quick_profile_section)
        .child(Divider::horizontal().build(kit))
        .child(policy_section)
        .child(staging_section)
        .child(verify_section)
        .child(Divider::horizontal().build(kit))
        .child(quality_section);
    if backend.has_speed_presets() {
        scroll_body = scroll_body.child(preset_section);
    }
    scroll_body = scroll_body
        .child(savings_guard_section)
        .child(Divider::horizontal().build(kit))
        .child(toggles_section);

    let scheme_idx = match s.appearance {
        ColorScheme::System => 0,
        ColorScheme::Light => 1,
        ColorScheme::Dark => 2,
    };
    let footer = col()
        .w_full()
        .gap(space::S2)
        .child(Divider::horizontal().build(kit))
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Theme").font(CAPTION_FONT).color(pal.t.text_secondary))
                .child(
                    SegmentedControl::new(&["Auto", "Light", "Dark"], Some(scheme_idx))
                        .fit()
                        .on_pick(|s: &mut AppState, idx, tx| {
                            let scheme = match idx {
                                1 => ColorScheme::Light,
                                2 => ColorScheme::Dark,
                                _ => ColorScheme::System,
                            };
                            s.set_appearance(scheme);
                            tx.set_color_scheme(scheme);
                        })
                        .build(kit),
                ),
        );

    col()
        .key("sidebar")
        .w(316.0)
        .h_full()
        .padding(SPACE_4)
        .gap(space::S3)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(header)
        .child(scroll_body.scroll(ScrollSpec::default()).grow(1.0).min_h(0.0))
        .child(footer)
}

fn detail_pane(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let sum = s.session_summary();
    let sel_count = s.selected_convertible_count();
    let sel_bytes = s.selected_convertible_bytes();

    let (before_label, before_val, after_val, saved_val, saved_sub) = if sum.converted_count > 0 {
        (
            "Before (Converted)",
            format_bytes(sum.before_bytes),
            format_bytes(sum.after_bytes),
            format_bytes_signed(sum.saved_bytes),
            format!("-{:.1}% smaller", sum.savings_pct),
        )
    } else {
        let est_low = (sel_bytes as f64 * 0.35) as u64;
        let est_high = (sel_bytes as f64 * 0.55) as u64;
        (
            "Queued Size",
            format_bytes(sel_bytes),
            "—".to_string(),
            if sel_bytes > 0 {
                format!("~{}–{}", format_bytes(est_low), format_bytes(est_high))
            } else {
                "0 B".to_string()
            },
            if sel_bytes > 0 {
                "estimated 35–55%".to_string()
            } else {
                "analyze a folder".to_string()
            },
        )
    };

    let target_codec = s.config.target_codec;
    let after_title = format!("After ({})", target_codec.label());
    let after_sub = format!("verified {}", s.config.encoder_detail());

    let kpi_row = row()
        .key("kpi-row")
        .w_full()
        .gap(space::S3)
        .child(kpi_card(pal, before_label, &before_val, "original bytes", pal.t.text))
        .child(kpi_card(pal, &after_title, &after_val, &after_sub, pal.t.text))
        .child(kpi_card(pal, "Space Saved", &saved_val, &saved_sub, pal.success))
        .child(kpi_card(
            pal,
            "Progress",
            &format!("{} done", sum.converted_count),
            &format!(
                "{} queued · {} kept · {} err",
                sel_count, sum.kept_count, sum.failed_count
            ),
            pal.t.text,
        ));

    let tab_idx = match s.tab {
        ActiveTab::Queue => Some(0),
        ActiveTab::Encoding => Some(1),
        ActiveTab::Report => Some(2),
        ActiveTab::Logs => Some(3),
        ActiveTab::Stats => None,
    };

    let tabs = SegmentedControl::new(
        &["Queue", "Encoding Options", "Savings Report", "Logs"],
        tab_idx,
    )
    .fit()
    .as_tabs()
    .on_pick(|s: &mut AppState, idx, _| {
        s.tab = match idx {
            1 => ActiveTab::Encoding,
            2 => ActiveTab::Report,
            3 => ActiveTab::Logs,
            _ => ActiveTab::Queue,
        };
    })
    .build(kit)
    .key("main-tabs");

    let start_label = if s.config.original_policy == OriginalPolicy::DeleteAfterVerify {
        format!("Convert & Verify ({sel_count}) · Delete Old")
    } else {
        format!("Convert & Verify ({sel_count})")
    };

    let action_btn = if s.is_busy() {
        Button::new("Stop")
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::Regular)
            .on_press(|s: &mut AppState| s.request_stop())
            .build(kit)
            .key("stop-btn")
    } else {
        Button::new(start_label)
            .variant(if s.config.original_policy == OriginalPolicy::DeleteAfterVerify {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Contrast
            })
            .control_size(ControlSize::Regular)
            .disabled(sel_count == 0 || !s.tools.supports_backend(s.config.backend))
            .on_press(|s: &mut AppState| s.request_start_conversion())
            .build(kit)
            .key("start-convert-btn")
    };

    let mut content = col()
        .key("detail-pane")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .padding(SPACE_5)
        .gap(SPACE_4)
        .child(kpi_row);

    if let Some(ref job) = s.active_job {
        content = content.child(active_job_card(job, kit, pal));
    }

    if let Some((is_err, ref msg)) = s.status_banner {
        content = content.child(
            Callout::new()
                .variant(if is_err {
                    CalloutVariant::Danger
                } else {
                    CalloutVariant::Info
                })
                .description(msg.clone())
                .build(kit)
                .key("status-banner"),
        );
    }

    if s.drop_hover {
        content = content.child(
            Callout::new()
                .variant(CalloutVariant::Info)
                .title("Drop Folder to Analyze")
                .description("Release to scan all video files inside the dropped folder.")
                .build(kit),
        );
    }

    content = content.child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .gap(space::S2)
            .child(tabs)
            .child(action_btn),
    );

    let tab_body = match s.tab {
        ActiveTab::Queue => queue_tab(s, kit, pal),
        ActiveTab::Encoding => encoding_tab(s, kit, pal),
        ActiveTab::Report => report_tab(s, kit, pal),
        ActiveTab::Logs => logs_tab(s, kit, pal),
        ActiveTab::Stats => stats_tab(s, kit, pal),
    };

    content.child(tab_body.grow(1.0).min_h(0.0))
}

fn kpi_card(pal: Palette, title: &str, value: &str, subtitle: &str, val_color: Color) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .padding(space::S3)
        .gap(4.0)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(text(title.to_string()).font(CAPTION_FONT).color(pal.t.text_secondary))
        .child(text(value.to_string()).truncate().font(KPI_VALUE_FONT).color(val_color))
        .child(
            text(subtitle.to_string())
                .truncate()
                .font(CAPTION_FONT)
                .color(pal.t.text_secondary),
        )
}

fn active_job_card(job: &ActiveJob, kit: &Kit, pal: Palette) -> El {
    let overall = if job.total_count > 0 {
        let base = job.done_count as f32 + (job.file_pct / 100.0).clamp(0.0, 1.0);
        Some((base / job.total_count as f32).clamp(0.0, 1.0))
    } else {
        None
    };

    col()
        .key("active-job-card")
        .w_full()
        .padding(SPACE_4)
        .gap(space::S2)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.accent.alpha(0.6))
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .gap(space::S2)
                .child(
                    row()
                        .gap(space::S2)
                        .center_y()
                        .child(
                            Badge::new(job.phase_label.clone())
                                .variant(BadgeVariant::Accent)
                                .build(kit),
                        )
                        .child(
                            text(job.current_file.clone())
                                .truncate()
                                .font(type_::LABEL)
                                .color(pal.t.text),
                        ),
                )
                .child(
                    text(job.detail.clone())
                        .font(MONO_FONT)
                        .color(pal.t.text_secondary),
                ),
        )
        .child(
            Progress::new(Some((job.file_pct / 100.0).clamp(0.0, 1.0)))
                .label("Current File")
                .show_value()
                .build(kit),
        )
        .child(
            Progress::new(overall)
                .label(format!(
                    "Overall Batch ({}/{})",
                    job.done_count, job.total_count
                ))
                .show_value()
                .build(kit),
        )
}

fn queue_tab(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let mut root = col().key("queue-tab").w_full().h_full().gap(space::S3);

    if s.items.is_empty() {
        return root.child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .padding(space::S6)
                .gap(space::S3)
                .radius(radius::LG)
                .fill(pal.t.card)
                .border(pal.hair, pal.t.card_border)
                .child(
                    text("No Media Analyzed Yet")
                        .font(type_::TITLE)
                        .color(pal.t.text),
                )
                .child(
                    text("Pick a folder in the sidebar (or drag and drop a folder here) and click Analyze. We'll inspect codecs via ffprobe, skip files already in HEVC/AV1/VP9, and verify every encode before touching originals.")
                        .w(460.0)
                        .wrap()
                        .font(type_::BODY)
                        .color(pal.t.text_secondary),
                ),
        );
    }

    // Codec summary pills + mount mode pill + tree/selection controls
    let target_codec = s.config.target_codec;
    let breakdown = s.codec_breakdown();
    let mut codec_row = row().gap(space::S2).center_y();
    let eff_in_place = s.effective_in_place_for_root();
    let mount_fs = s
        .resolved_mount
        .as_ref()
        .map(|m| m.fstype.as_str())
        .unwrap_or("local");
    codec_row = codec_row.child(
        Badge::new(if eff_in_place {
            format!("In-Place ({mount_fs})")
        } else {
            format!("Staged ({mount_fs})")
        })
        .variant(if eff_in_place {
            BadgeVariant::Success
        } else {
            BadgeVariant::Subtle
        })
        .build(kit),
    );
    for (codec, count, bytes) in breakdown.into_iter().take(4) {
        let variant = if target_codec.should_skip_codec(&codec) {
            BadgeVariant::Success
        } else {
            BadgeVariant::Neutral
        };
        codec_row = codec_row.child(
            Badge::new(format!("{codec}: {count} ({})", format_bytes(bytes)))
                .variant(variant)
                .build(kit),
        );
    }

    let mut right_actions = row().gap(space::S2).center_y();
    if s.has_subfolders() {
        right_actions = right_actions
            .child(
                Button::new("Expand All")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut AppState| s.expand_all_dirs())
                    .build(kit)
                    .key("expand-all-btn"),
            )
            .child(
                Button::new("Collapse All")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut AppState| s.collapse_all_dirs())
                    .build(kit)
                    .key("collapse-all-btn"),
            );
    }
    right_actions = right_actions
        .child(
            Button::new("Select Convertible")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(s.is_busy())
                .on_press(|s: &mut AppState| s.select_all_convertible())
                .build(kit),
        )
        .child(
            Button::new("Clear")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(s.is_busy())
                .on_press(|s: &mut AppState| s.select_none())
                .build(kit),
        );

    let toolbar = row()
        .w_full()
        .justify_between()
        .center_y()
        .gap(space::S2)
        .child(codec_row)
        .child(right_actions);

    let tree_rows = s.build_queue_tree();
    let mut list = col().key("media-list").w_full().gap(space::S1);
    for trow in tree_rows {
        match trow {
            TreeRow::Dir {
                key,
                name,
                depth,
                expanded,
                total_files,
                convertible_files,
                selected_convertible,
                already_files,
                converted_files,
                total_bytes,
            } => {
                list = list.child(dir_row(
                    key,
                    name,
                    depth,
                    expanded,
                    total_files,
                    convertible_files,
                    selected_convertible,
                    already_files,
                    converted_files,
                    total_bytes,
                    s.is_busy(),
                    kit,
                    pal,
                ));
            }
            TreeRow::File {
                item_idx,
                depth,
                file_name,
            } => {
                if let Some(item) = s.items.get(item_idx) {
                    list = list.child(media_row(
                        item_idx,
                        item,
                        &file_name,
                        depth,
                        target_codec,
                        s.config.force_reencode,
                        s.is_busy(),
                        kit,
                        pal,
                    ));
                }
            }
        }
    }

    root = root
        .child(toolbar)
        .child(
            list.scroll(ScrollSpec::default())
                .w_full()
                .grow(1.0)
                .min_h(0.0),
        );
    root
}

#[allow(clippy::too_many_arguments)]
fn dir_row(
    dir_key: String,
    name: String,
    depth: usize,
    expanded: bool,
    total_files: usize,
    convertible_files: usize,
    selected_convertible: usize,
    already_files: usize,
    converted_files: usize,
    total_bytes: u64,
    busy: bool,
    kit: &Kit,
    pal: Palette,
) -> El {
    let all_selected = convertible_files > 0 && selected_convertible == convertible_files;
    let some_selected = selected_convertible > 0 && selected_convertible < convertible_files;

    let key_for_cb = dir_key.clone();
    let mut cb = Checkbox::new(all_selected)
        .indeterminate(some_selected)
        .label(format!("Select folder {name}"))
        .hide_label();
    if convertible_files > 0 && !busy {
        cb = cb.on_toggle(move |s: &mut AppState| s.toggle_dir_selection(&key_for_cb));
    } else {
        cb = cb.disabled(true);
    }

    let key_for_toggle = dir_key.clone();
    let chevron = if expanded { "▾" } else { "▸" };
    let mut parts = vec![format!(
        "{total_files} file{}",
        if total_files == 1 { "" } else { "s" }
    )];
    if convertible_files > 0 {
        parts.push(format!("{selected_convertible}/{convertible_files} queued"));
    }
    if converted_files > 0 {
        parts.push(format!("{converted_files} done"));
    }
    if already_files > 0 {
        parts.push(format!("{already_files} skipped"));
    }
    parts.push(format_bytes(total_bytes));
    let summary_text = parts.join(" · ");

    let header_btn = row()
        .key(format!("dir-toggle-{dir_key}"))
        .role("button")
        .label(format!("Toggle folder {name}"))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .grow(1.0)
        .min_w(0.0)
        .py(2.0)
        .gap(space::S2)
        .center_y()
        .on_press(move |s: &mut AppState| s.toggle_dir_expand(key_for_toggle.clone()))
        .child(
            text(chevron)
                .w(14.0)
                .font(type_::LABEL)
                .color(pal.accent),
        )
        .child(
            text(name)
                .truncate()
                .font(type_::LABEL)
                .color(pal.t.text),
        )
        .child(spacer())
        .child(
            text(summary_text)
                .font(CAPTION_FONT)
                .color(pal.t.text_secondary),
        );

    let indent = (depth as f32) * 20.0;
    row()
        .key(format!("dir-row-{dir_key}"))
        .w_full()
        .pl(indent)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .px(space::S3)
                .py(space::S2)
                .gap(space::S2)
                .center_y()
                .radius(radius::MD)
                .fill(pal.accent.alpha(0.08))
                .border(pal.hair, pal.accent.alpha(0.28))
                .child(cb.build(kit))
                .child(header_btn),
        )
}

#[allow(clippy::too_many_arguments)]
fn media_row(
    idx: usize,
    item: &MediaItem,
    display_name: &str,
    depth: usize,
    target_codec: TargetCodec,
    force_reencode: bool,
    busy: bool,
    kit: &Kit,
    pal: Palette,
) -> El {
    let queueable = item.status.is_queueable(force_reencode);

    let mut cb = Checkbox::new(item.selected && queueable)
        .label(format!("Select {}", item.rel_path))
        .hide_label();
    if queueable && !busy {
        cb = cb.on_toggle(move |s: &mut AppState| s.toggle_item(idx));
    } else {
        cb = cb.disabled(true);
    }

    let meta_line = match &item.probe {
        Some(p) => format!(
            "{} · {}x{} · {} · {} · {} audio · {} sub",
            p.video_codec,
            p.width,
            p.height,
            format_bytes(p.size_bytes),
            format_duration(p.duration_secs),
            p.audio_streams,
            p.subtitle_streams
        ),
        None => "ffprobe failed".to_string(),
    };

    let status_el = match &item.status {
        ItemStatus::Convertible => Badge::new("Convertible").variant(BadgeVariant::Accent).build(kit),
        ItemStatus::AlreadyEfficient => Badge::new(format!("Already {}", target_codec.label()))
            .variant(BadgeVariant::Success)
            .build(kit),
        ItemStatus::TooSmall => Badge::new("Small (<min)").variant(BadgeVariant::Subtle).build(kit),
        ItemStatus::ProbeError(_) => Badge::new("Probe Error").variant(BadgeVariant::Danger).build(kit),
        ItemStatus::Staging => Badge::new("Staging...").variant(BadgeVariant::Accent).build(kit),
        ItemStatus::Encoding { detail, .. } => {
            Badge::new(detail.clone()).variant(BadgeVariant::Accent).build(kit)
        }
        ItemStatus::Verifying => Badge::new("Verifying...").variant(BadgeVariant::Warning).build(kit),
        ItemStatus::Finalizing => Badge::new("Finalizing...").variant(BadgeVariant::Warning).build(kit),
        ItemStatus::Converted {
            saved_bytes,
            savings_pct_tenths,
            original_deleted,
            ..
        } => {
            let pct = *savings_pct_tenths as f32 / 10.0;
            row()
                .gap(space::S1)
                .center_y()
                .child(
                    Badge::new(format!(
                        "Verified ✓ -{} ({:.1}%)",
                        format_bytes_signed(*saved_bytes),
                        pct
                    ))
                    .variant(BadgeVariant::Success)
                    .build(kit),
                )
                .child(
                    Badge::new(if *original_deleted {
                        "Orig Deleted"
                    } else {
                        "Orig Kept"
                    })
                    .variant(if *original_deleted {
                        BadgeVariant::Warning
                    } else {
                        BadgeVariant::Subtle
                    })
                    .build(kit),
                )
        }
        ItemStatus::KeptOriginal { .. } => {
            Badge::new("Kept Orig").variant(BadgeVariant::Warning).build(kit)
        }
        ItemStatus::Failed { .. } => Badge::new("Failed").variant(BadgeVariant::Danger).build(kit),
    };

    let mut info_col = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(display_name.to_string())
                .truncate()
                .font(type_::LABEL)
                .color(pal.t.text),
        )
        .child(
            text(meta_line)
                .truncate()
                .font(CAPTION_FONT)
                .color(pal.t.text_secondary),
        );

    match &item.status {
        ItemStatus::Failed { reason }
        | ItemStatus::KeptOriginal { reason }
        | ItemStatus::ProbeError(reason) => {
            info_col = info_col.child(
                text(reason.clone())
                    .w_full()
                    .wrap()
                    .font(CAPTION_FONT)
                    .color(pal.danger),
            );
        }
        ItemStatus::Converted { verify_summary, .. } => {
            info_col = info_col.child(
                text(format!("Verified: {verify_summary}"))
                    .truncate()
                    .font(CAPTION_FONT)
                    .color(pal.success),
            );
        }
        _ => {}
    }

    let indent = (depth as f32) * 20.0;
    let card = row()
        .grow(1.0)
        .min_w(0.0)
        .px(space::S3)
        .py(space::S2)
        .gap(space::S3)
        .center_y()
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(cb.build(kit))
        .child(info_col)
        .child(status_el);

    row()
        .key(format!("media-row-{idx}"))
        .w_full()
        .pl(indent)
        .child(card)
}

fn encoding_tab(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let codec = s.config.target_codec;
    let backend = s.config.backend;
    let busy = s.is_busy();
    let cfg = s.effective_config();
    let q_metric = cfg.quality_metric_label();
    let active_preset = cfg.active_quality_preset();

    let header = row()
        .w_full()
        .justify_between()
        .center_y()
        .gap(space::S2)
        .child(
            col()
                .gap(2.0)
                .child(
                    row()
                        .gap(space::S2)
                        .center_y()
                        .child(
                            text(format!(
                                "{} · {} Configuration",
                                backend.long_label(),
                                codec.label()
                            ))
                            .font(type_::LABEL)
                            .color(pal.t.text),
                        )
                        .child(
                            Badge::new(
                                active_preset
                                    .map(QualityPreset::title)
                                    .unwrap_or("Custom Profile"),
                            )
                            .variant(if active_preset.is_some() {
                                BadgeVariant::Accent
                            } else {
                                BadgeVariant::Neutral
                            })
                            .build(kit),
                        ),
                )
                .child(
                    text(format!(
                        "Active: {} · {} · {} {:.1} · Preset {} · Scale: {} · FPS: {}",
                        cfg.active_encoder_name(),
                        cfg.container.label(),
                        q_metric,
                        cfg.rf,
                        cfg.preset_summary(),
                        cfg.max_resolution.label(),
                        cfg.frame_rate_cap.label()
                    ))
                    .font(CAPTION_FONT)
                    .color(pal.t.text_secondary),
                ),
        )
        .child(
            Button::new("Reset Defaults")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .on_press(|s: &mut AppState| s.reset_codec_defaults())
                .build(kit)
                .key("reset-codec-defaults-btn"),
        );

    // HandBrake-style 1-Click Quality Profile Cards (Archival / General / Streaming)
    let mut preset_row = row().key("preset-cards-row").w_full().gap(space::S2);
    for preset in QualityPreset::ALL {
        let selected = active_preset == Some(preset);
        let key = match preset {
            QualityPreset::ArchivalMaster => "preset-card-archival",
            QualityPreset::GeneralLibrary => "preset-card-general",
            QualityPreset::StreamingMobile => "preset-card-streaming",
        };
        let card = col()
            .key(key)
            .role("button")
            .label(format!("Apply {} preset", preset.title()))
            .focusable(true)
            .cursor(Cursor::Pointer)
            .grow(1.0)
            .min_w(0.0)
            .padding(space::S3)
            .gap(4.0)
            .radius(radius::MD)
            .fill(if selected {
                pal.accent.alpha(0.14)
            } else {
                pal.t.card
            })
            .border(
                pal.hair,
                if selected {
                    pal.accent.alpha(0.85)
                } else {
                    pal.t.card_border
                },
            )
            .hover(pal.t.hover)
            .press(pal.t.press)
            .on_press(move |s: &mut AppState| s.apply_quality_preset(preset))
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(text(preset.title()).font(type_::LABEL).color(pal.t.text))
                    .child(if selected {
                        Badge::new("Active").variant(BadgeVariant::Accent).build(kit)
                    } else {
                        Badge::new("Apply").variant(BadgeVariant::Subtle).build(kit)
                    }),
            )
            .child(
                text(preset.summary())
                    .truncate()
                    .font(MONO_FONT)
                    .color(pal.accent),
            )
            .child(
                text(preset.description())
                    .w_full()
                    .wrap()
                    .font(CAPTION_FONT)
                    .color(pal.t.text_secondary),
            );
        preset_row = preset_row.child(card);
    }

    // HandBrake-style Sub-Tabs: Video | Dimensions & Filters | Audio, Subtitles & CLI
    let sub_idx = match s.encoding_sub_tab {
        EncodingSubTab::Video => 0,
        EncodingSubTab::Dimensions => 1,
        EncodingSubTab::AudioSubs => 2,
    };
    let sub_tabs = SegmentedControl::new(
        &["Video & Codec", "Dimensions & Filters", "Audio, Subtitles & CLI"],
        Some(sub_idx),
    )
    .width(None)
    .as_tabs()
    .on_pick(|s: &mut AppState, idx, _| {
        s.encoding_sub_tab = match idx {
            1 => EncodingSubTab::Dimensions,
            2 => EncodingSubTab::AudioSubs,
            _ => EncodingSubTab::Video,
        };
    })
    .build(kit)
    .key("encoding-sub-tabs");

    let sub_body = match s.encoding_sub_tab {
        EncodingSubTab::Video => encoding_video_subtab(s, &cfg, kit, pal),
        EncodingSubTab::Dimensions => encoding_dimensions_subtab(&cfg, kit, pal),
        EncodingSubTab::AudioSubs => encoding_audio_subs_subtab(s, &cfg, kit, pal),
    };

    col()
        .key("encoding-tab")
        .w_full()
        .h_full()
        .gap(space::S3)
        .child(header)
        .child(preset_row)
        .child(sub_tabs)
        .child(
            sub_body
                .scroll(ScrollSpec::default())
                .w_full()
                .grow(1.0)
                .min_h(0.0),
        )
}

fn encoding_video_subtab(
    s: &AppState,
    cfg: &crate::media::ConvertConfig,
    kit: &Kit,
    pal: Palette,
) -> El {
    let codec = cfg.target_codec;
    let backend = cfg.backend;
    let busy = s.is_busy();
    let q_metric = cfg.quality_metric_label();

    let backend_idx = match backend {
        EncodeBackend::HandBrakeCpu => 0,
        EncodeBackend::FfmpegCpu => 1,
        EncodeBackend::FfmpegVaapi => 2,
        EncodeBackend::FfmpegNvenc => 3,
    };
    let codec_idx = TargetCodec::ALL
        .iter()
        .position(|&c| c == codec)
        .unwrap_or(1);
    let eff_depth = cfg.effective_bit_depth();
    let depth_idx = match eff_depth {
        BitDepth::Bit8 => 0,
        BitDepth::Bit10 => 1,
    };
    let container_idx = match cfg.container {
        ContainerFormat::Mkv => 0,
        ContainerFormat::Mp4 => 1,
        ContainerFormat::Webm => 2,
    };
    let gpu_badge_opt = s.tools.any_gpu_badge();

    let format_card = col()
        .key("enc-video-format-card")
        .w_full()
        .padding(SPACE_4)
        .gap(space::S3)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Engine, Video Codec, Bit Depth & Container")
                        .font(type_::LABEL)
                        .color(pal.t.text),
                )
                .child(
                    Badge::new(match &gpu_badge_opt {
                        Some(label) => format!("GPU: {label}"),
                        None => "CPU Only".to_string(),
                    })
                    .variant(if gpu_badge_opt.is_some() {
                        BadgeVariant::Success
                    } else {
                        BadgeVariant::Subtle
                    })
                    .build(kit),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    text("Encoder Backend")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(
                    SegmentedControl::new(
                        &[
                            EncodeBackend::HandBrakeCpu.long_label(),
                            EncodeBackend::FfmpegCpu.long_label(),
                            EncodeBackend::FfmpegVaapi.long_label(),
                            EncodeBackend::FfmpegNvenc.long_label(),
                        ],
                        Some(backend_idx),
                    )
                    .width(None)
                    .on_pick(|s: &mut AppState, idx, _| {
                        s.set_backend(match idx {
                            1 => EncodeBackend::FfmpegCpu,
                            2 => EncodeBackend::FfmpegVaapi,
                            3 => EncodeBackend::FfmpegNvenc,
                            _ => EncodeBackend::HandBrakeCpu,
                        });
                    })
                    .build(kit)
                    .key("enc-backend-segment"),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    text("Video Codec")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(
                    SegmentedControl::new(
                        &["H.264", "HEVC", "AV1", "VP9", "ProRes"],
                        Some(codec_idx),
                    )
                    .width(None)
                    .on_pick(|s: &mut AppState, idx, _| {
                        if let Some(&c) = TargetCodec::ALL.get(idx) {
                            s.set_target_codec(c);
                        }
                    })
                    .build(kit)
                    .key("enc-codec-segment"),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(SPACE_4)
                .child(
                    col()
                        .grow(1.0)
                        .gap(space::S1)
                        .child(
                            text("Bit Depth")
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                        )
                        .child(
                            SegmentedControl::new(
                                &[BitDepth::Bit8.label(), BitDepth::Bit10.label()],
                                Some(depth_idx),
                            )
                            .width(None)
                            .on_pick(|s: &mut AppState, idx, _| {
                                s.set_bit_depth(if idx == 0 {
                                    BitDepth::Bit8
                                } else {
                                    BitDepth::Bit10
                                });
                            })
                            .build(kit)
                            .key("enc-bitdepth-segment"),
                        ),
                )
                .child(
                    col()
                        .grow(1.0)
                        .gap(space::S1)
                        .child(
                            text("Container")
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                        )
                        .child(
                            SegmentedControl::new(
                                &["MKV", "MP4 Faststart", "WebM"],
                                Some(container_idx),
                            )
                            .width(None)
                            .on_pick(|s: &mut AppState, idx, _| {
                                s.set_container(match idx {
                                    1 => ContainerFormat::Mp4,
                                    2 => ContainerFormat::Webm,
                                    _ => ContainerFormat::Mkv,
                                });
                            })
                            .build(kit)
                            .key("enc-container-segment"),
                        ),
                ),
        )
        .child(
            text(match (backend, codec, eff_depth) {
                (_, TargetCodec::ProRes, _) => {
                    "Apple ProRes 10-bit 4:2:2: intra-frame editing intermediate (great for DaVinci Resolve; Min Savings Guard set to 0%)."
                }
                (_, TargetCodec::Vp9, _) => {
                    "VP9 (libvpx-vp9 / HandBrake VP9 / VAAPI): open web & YouTube codec, pairs well with WebM or MKV."
                }
                (EncodeBackend::FfmpegVaapi, TargetCodec::H264, _) => {
                    "AMD/Intel VAAPI h264_vaapi (nv12 8-bit): hardware-accelerated H.264."
                }
                (EncodeBackend::FfmpegVaapi, TargetCodec::Hevc, BitDepth::Bit10) => {
                    "AMD/Intel VAAPI hevc_vaapi (p010 10-bit Main10 + B-frames): 5-15x faster than CPU with 10-bit precision."
                }
                (EncodeBackend::FfmpegVaapi, TargetCodec::Hevc, BitDepth::Bit8) => {
                    "AMD/Intel VAAPI hevc_vaapi (nv12 8-bit Main + B-frames): ultra-fast SDR hardware HEVC."
                }
                (EncodeBackend::FfmpegVaapi, TargetCodec::Av1, BitDepth::Bit10) => {
                    "AMD/Intel VAAPI av1_vaapi (p010 10-bit): hardware AV1 encoding using global_quality."
                }
                (EncodeBackend::FfmpegVaapi, TargetCodec::Av1, BitDepth::Bit8) => {
                    "AMD/Intel VAAPI av1_vaapi (nv12 8-bit): hardware AV1 SDR encoding using global_quality."
                }
                (EncodeBackend::FfmpegNvenc, TargetCodec::H264, _) => {
                    "NVIDIA NVENC h264_nvenc (8-bit, VBR CQ + Spatial AQ + HQ tune): ultra-fast GeForce/RTX H.264."
                }
                (EncodeBackend::FfmpegNvenc, TargetCodec::Hevc, BitDepth::Bit10) => {
                    "NVIDIA NVENC hevc_nvenc (p010le 10-bit Main10, VBR CQ + Spatial AQ): fast high-quality GeForce/RTX HEVC."
                }
                (EncodeBackend::FfmpegNvenc, TargetCodec::Hevc, BitDepth::Bit8) => {
                    "NVIDIA NVENC hevc_nvenc (8-bit, VBR CQ + Spatial AQ): fast SDR GeForce/RTX HEVC."
                }
                (EncodeBackend::FfmpegNvenc, TargetCodec::Av1, BitDepth::Bit10) => {
                    "NVIDIA NVENC av1_nvenc (p010le 10-bit, VBR CQ + Spatial AQ): hardware AV1 on RTX 40/50 series GPUs."
                }
                (EncodeBackend::FfmpegNvenc, TargetCodec::Av1, BitDepth::Bit8) => {
                    "NVIDIA NVENC av1_nvenc (8-bit, VBR CQ + Spatial AQ): hardware SDR AV1 on RTX 40/50 series GPUs."
                }
                (_, TargetCodec::H264, BitDepth::Bit8) => {
                    "x264 8-bit: maximum device/hardware compatibility across TVs, consoles, and browsers."
                }
                (_, TargetCodec::H264, BitDepth::Bit10) => {
                    "x264 10-bit: better gradient precision & compression than 8-bit, software-decode on most hardware."
                }
                (_, TargetCodec::Hevc, BitDepth::Bit8) => {
                    "x265 8-bit: broad modern hardware decode support for SDR content."
                }
                (_, TargetCodec::Hevc, BitDepth::Bit10) => {
                    "x265 10-bit: recommended default — reduces color banding even on 8-bit sources and preserves HDR10/DV."
                }
                (_, TargetCodec::Av1, BitDepth::Bit8) => {
                    "SVT-AV1 8-bit: compact SDR encodes with modern browser & GPU decode support."
                }
                (_, TargetCodec::Av1, BitDepth::Bit10) => {
                    "SVT-AV1 10-bit: highest archival compression efficiency, reduced banding, and full HDR support."
                }
            })
            .w_full()
            .wrap()
            .font(CAPTION_FONT)
            .color(pal.t.text_secondary),
        );

    // Card 2: Quality & Speed (or ProRes Profile selector when ProRes is selected)
    let quality_card = if codec == TargetCodec::ProRes {
        let pr_idx = ProResProfile::ALL
            .iter()
            .position(|&p| p == cfg.prores_profile)
            .unwrap_or(2);
        let pr_labels: Vec<&str> = ProResProfile::ALL.iter().map(|p| p.label()).collect();
        col()
            .w_full()
            .padding(SPACE_4)
            .gap(space::S3)
            .radius(radius::MD)
            .fill(pal.t.card)
            .border(pal.hair, pal.t.card_border)
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(
                        text("Apple ProRes Quality Profile")
                            .font(type_::LABEL)
                            .color(pal.t.text),
                    )
                    .child(
                        Badge::new(format!("ProRes {}", cfg.prores_profile.label()))
                            .variant(BadgeVariant::Accent)
                            .build(kit),
                    ),
            )
            .child(
                SegmentedControl::new(&pr_labels, Some(pr_idx))
                    .width(None)
                    .on_pick(|s: &mut AppState, idx, _| {
                        if let Some(&p) = ProResProfile::ALL.get(idx) {
                            s.set_prores_profile(p);
                        }
                    })
                    .build(kit)
                    .key("enc-prores-profile-segment"),
            )
            .child(
                text("Proxy/LT = lightweight offline editing · Standard/HQ = broadcast master · 4444 = alpha + full chroma.")
                    .w_full()
                    .wrap()
                    .font(CAPTION_FONT)
                    .color(pal.t.text_secondary),
            )
    } else {
        let full_preset_idx = EncoderPreset::ALL
            .iter()
            .position(|&p| p == cfg.preset)
            .unwrap_or(4);
        let full_preset_labels = cfg.full_preset_labels();
        let q_range = cfg.quality_slider_range();
        let q_min = *q_range.start();
        let q_max = *q_range.end();
        let q_step = cfg.quality_slider_step();

        let mut qc = col()
            .w_full()
            .padding(SPACE_4)
            .gap(space::S3)
            .radius(radius::MD)
            .fill(pal.t.card)
            .border(pal.hair, pal.t.card_border)
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(
                        text(match backend {
                            EncodeBackend::FfmpegVaapi => {
                                format!("Hardware CQP Quality ({q_metric})")
                            }
                            EncodeBackend::FfmpegNvenc => {
                                format!("NVIDIA NVENC Constant Quality ({q_metric}) & Preset")
                            }
                            _ => format!("Constant Quality ({q_metric}) & Encoder Speed"),
                        })
                        .font(type_::LABEL)
                        .color(pal.t.text),
                    )
                    .child(
                        Badge::new(format!("{q_metric} {:.1}", cfg.rf))
                            .variant(BadgeVariant::Accent)
                            .build(kit),
                    ),
            )
            .child(
                Slider::new("enc-rf-slider", cfg.rf)
                    .range(q_range)
                    .step(q_step)
                    .label(format!(
                        "Quality {q_metric} ({q_min:.0} = archival master, {q_max:.0} = smallest file)"
                    ))
                    .value_text(format!("{q_metric} {:.1}", cfg.rf))
                    .disabled(busy)
                    .fill()
                    .on_change(|s: &mut AppState, val, done| {
                        s.set_rf(val);
                        if done {
                            s.persist_settings();
                        }
                    })
                    .build(kit),
            );

        if backend == EncodeBackend::FfmpegVaapi {
            let dev_str = s
                .tools
                .vaapi_device
                .as_deref()
                .unwrap_or("/dev/dri/renderD128");
            let upload_fmt = if eff_depth == BitDepth::Bit10 {
                "p010 (10-bit)"
            } else {
                "nv12 (8-bit)"
            };
            qc = qc.child(
                text(format!(
                    "VAAPI hardware silicon runs at full fixed-function speed · Device: {dev_str} · Surface: {upload_fmt}"
                ))
                .w_full()
                .wrap()
                .font(CAPTION_FONT)
                .color(pal.success),
            );
        } else {
            let preset_flag = if backend == EncodeBackend::HandBrakeCpu {
                "--encoder-preset"
            } else {
                "-preset"
            };
            qc = qc.child(
                col()
                    .w_full()
                    .gap(space::S1)
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .center_y()
                            .child(
                                text(if backend == EncodeBackend::FfmpegNvenc {
                                    "NVIDIA NVENC Speed / Quality Preset (p1–p7)".to_string()
                                } else {
                                    format!("{} Speed / Compression Preset", codec.label())
                                })
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                            )
                            .child(
                                text(format!("{preset_flag} {}", cfg.preset_summary()))
                                    .font(MONO_FONT)
                                    .color(pal.accent),
                            ),
                    )
                    .child(
                        SegmentedControl::new(&full_preset_labels, Some(full_preset_idx))
                            .width(None)
                            .on_pick(|s: &mut AppState, idx, _| {
                                if let Some(&preset) = EncoderPreset::ALL.get(idx) {
                                    s.set_preset(preset);
                                }
                            })
                            .build(kit)
                            .key("enc-full-preset-segment"),
                    ),
            );
            if backend == EncodeBackend::FfmpegNvenc {
                let nv_info = match &s.tools.nvenc_gpu_name {
                    Some(name) => format!(
                        "Detected {name} · VBR CQ + HQ tune + Spatial AQ enabled (p6/p7 adds quarter-res multipass)"
                    ),
                    None => "No NVIDIA GPU detected via nvidia-smi on this host (preview only — select HandBrake, FFmpeg CPU, or VAAPI on AMD/Intel systems)".to_string(),
                };
                qc = qc.child(
                    text(nv_info)
                        .w_full()
                        .wrap()
                        .font(CAPTION_FONT)
                        .color(if s.tools.nvenc_gpu_name.is_some() {
                            pal.success
                        } else {
                            pal.warning
                        }),
                );
            }
        }
        qc
    };

    // Card 3: Codec-Specific Tuning (Tune, Profile, AV1 Film Grain)
    let tunes = codec.tune_options();
    let tune_labels: Vec<&str> = tunes.iter().map(|t| t.label()).collect();
    let tune_idx = tunes.iter().position(|&t| t == cfg.tune).unwrap_or(0);

    let profiles = codec.profile_options(eff_depth);
    let profile_labels: Vec<&str> = profiles.iter().map(|(_, lbl)| *lbl).collect();
    let profile_idx = profiles
        .iter()
        .position(|(p, _)| *p == cfg.profile)
        .unwrap_or(0);

    let mut tuning_card = col()
        .w_full()
        .padding(SPACE_4)
        .gap(space::S3)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(
            text(format!("{} Codec-Specific Tuning", codec.label()))
                .font(type_::LABEL)
                .color(pal.t.text),
        );

    if !backend.is_gpu() && tunes.len() > 1 {
        tuning_card = tuning_card.child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    text("Encoder Tune")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(
                    SegmentedControl::new(&tune_labels, Some(tune_idx))
                        .width(None)
                        .on_pick(|s: &mut AppState, idx, _| {
                            let opts = s.config.target_codec.tune_options();
                            if let Some(&t) = opts.get(idx) {
                                s.set_tune(t);
                            }
                        })
                        .build(kit)
                        .key("enc-tune-segment"),
                ),
        );
    }

    if profiles.len() > 1 {
        tuning_card = tuning_card.child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    text("Encoder Profile")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(
                    SegmentedControl::new(&profile_labels, Some(profile_idx))
                        .width(None)
                        .on_pick(|s: &mut AppState, idx, _| {
                            let opts = s
                                .config
                                .target_codec
                                .profile_options(s.config.effective_bit_depth());
                            if let Some(&(p, _)) = opts.get(idx) {
                                s.set_profile(p);
                            }
                        })
                        .build(kit)
                        .key("enc-profile-segment"),
                ),
        );
    }

    if codec == TargetCodec::Av1 && !backend.is_gpu() {
        let grain_choices: &[u8] = &[0, 4, 8, 15];
        let grain_idx = grain_choices
            .iter()
            .position(|&g| g == cfg.av1_film_grain)
            .unwrap_or(0);
        tuning_card = tuning_card.child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            text("AV1 Film Grain Synthesis (-x film-grain)")
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                        )
                        .child(
                            text("preserves organic film texture at lower bitrates")
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                        ),
                )
                .child(
                    SegmentedControl::new(
                        &["Off (0)", "Subtle (4)", "Medium (8)", "Heavy Film (15)"],
                        Some(grain_idx),
                    )
                    .width(None)
                    .on_pick(|s: &mut AppState, idx, _| {
                        let grain = match idx {
                            1 => 4,
                            2 => 8,
                            3 => 15,
                            _ => 0,
                        };
                        s.set_av1_film_grain(grain);
                    })
                    .build(kit)
                    .key("enc-av1-grain-segment"),
                ),
        );
    }

    let mut inner = col()
        .w_full()
        .pb(SPACE_5)
        .gap(space::S3)
        .child(format_card)
        .child(quality_card);
    if (!backend.is_gpu() && tunes.len() > 1)
        || profiles.len() > 1
        || (codec == TargetCodec::Av1 && !backend.is_gpu())
    {
        inner = inner.child(tuning_card);
    }
    inner
}

fn encoding_dimensions_subtab(
    cfg: &crate::media::ConvertConfig,
    kit: &Kit,
    pal: Palette,
) -> El {
    let res_idx = MaxResolution::ALL
        .iter()
        .position(|&r| r == cfg.max_resolution)
        .unwrap_or(0);
    let res_labels: Vec<&str> = MaxResolution::ALL.iter().map(|r| r.label()).collect();

    let fps_idx = FrameRateCap::ALL
        .iter()
        .position(|&f| f == cfg.frame_rate_cap)
        .unwrap_or(0);
    let fps_labels: Vec<&str> = FrameRateCap::ALL.iter().map(|f| f.label()).collect();

    let eff_depth = cfg.effective_bit_depth();
    let supports_hdr = cfg.target_codec.supports_hdr_metadata(eff_depth);

    let dim_card = col()
        .key("enc-dimensions-card")
        .w_full()
        .padding(SPACE_4)
        .gap(space::S3)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(
            text("Dimensions & Resolution Limit (Never Upscales)")
                .font(type_::LABEL)
                .color(pal.t.text),
        )
        .child(
            SegmentedControl::new(&res_labels, Some(res_idx))
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    if let Some(&r) = MaxResolution::ALL.get(idx) {
                        s.set_max_resolution(r);
                    }
                })
                .build(kit)
                .key("enc-resolution-segment"),
        )
        .child(
            text("Limits maximum width/height while keeping aspect ratio intact. Videos smaller than the limit keep their original resolution.")
                .w_full()
                .wrap()
                .font(CAPTION_FONT)
                .color(pal.t.text_secondary),
        )
        .child(Divider::horizontal().build(kit))
        .child(
            text("Peak Framerate Cap (--pfr / -fpsmax)")
                .font(type_::LABEL)
                .color(pal.t.text),
        )
        .child(
            SegmentedControl::new(&fps_labels, Some(fps_idx))
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    if let Some(&f) = FrameRateCap::ALL.get(idx) {
                        s.set_frame_rate_cap(f);
                    }
                })
                .build(kit)
                .key("enc-fps-segment"),
        );

    let filters_card = col()
        .w_full()
        .padding(SPACE_4)
        .gap(space::S3)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(text("Video Filters & HDR").font(type_::LABEL).color(pal.t.text))
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    col()
                        .gap(2.0)
                        .child(text("Comb Detect & Decomb").font(type_::BODY).color(pal.t.text))
                        .child(
                            text("Deinterlaces only interlaced frames automatically (leaves progressive film untouched).")
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                        ),
                )
                .child(
                    Switch::new(cfg.decomb)
                        .label("Decomb")
                        .hide_label()
                        .on_toggle(|s: &mut AppState| s.toggle_decomb())
                        .build(kit)
                        .key("enc-decomb-switch"),
                ),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    col()
                        .gap(2.0)
                        .child(text("Auto-Crop Black Bars").font(type_::BODY).color(pal.t.text))
                        .child(
                            text("HandBrake auto-crop removes letterbox/pillarbox bars (off by default to preserve framing).")
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                        ),
                )
                .child(
                    Switch::new(cfg.auto_crop)
                        .label("Auto-Crop Filter")
                        .hide_label()
                        .on_toggle(|s: &mut AppState| s.toggle_auto_crop())
                        .build(kit)
                        .key("enc-autocrop-switch"),
                ),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    col()
                        .gap(2.0)
                        .child(
                            text(if supports_hdr {
                                "Preserve HDR Dynamic Metadata"
                            } else {
                                "Preserve HDR (Requires 10-bit HEVC or AV1)"
                            })
                            .font(type_::BODY)
                            .color(if supports_hdr {
                                pal.t.text
                            } else {
                                pal.t.text_secondary
                            }),
                        )
                        .child(
                            text("Passes HDR10+ / Dolby Vision metadata through on 10-bit HEVC and AV1 encodes.")
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                        ),
                )
                .child(
                    Switch::new(cfg.preserve_hdr && supports_hdr)
                        .label("Preserve HDR")
                        .hide_label()
                        .on_toggle(|s: &mut AppState| s.toggle_preserve_hdr())
                        .build(kit)
                        .key("enc-hdr-switch"),
                ),
        );

    col()
        .w_full()
        .pb(SPACE_5)
        .gap(space::S3)
        .child(dim_card)
        .child(filters_card)
}

fn encoding_audio_subs_subtab(
    s: &AppState,
    cfg: &crate::media::ConvertConfig,
    kit: &Kit,
    pal: Palette,
) -> El {
    let codec = cfg.target_codec;
    let backend = cfg.backend;
    let audio_idx = match cfg.audio_mode {
        AudioMode::CopyAll => 0,
        AudioMode::Aac192 => 1,
        AudioMode::Aac128 => 2,
        AudioMode::Opus128 => 3,
    };
    let sub_idx = match cfg.subtitle_mode {
        SubtitleMode::CopyAll => 0,
        SubtitleMode::Drop => 1,
    };
    let cli_preview = build_encode_preview(cfg, s.tools.vaapi_device.as_deref());

    let streams_card = col()
        .key("enc-audio-subs-card")
        .w_full()
        .padding(SPACE_4)
        .gap(space::S3)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(
            text("Audio, Subtitles & Advanced Options")
                .font(type_::LABEL)
                .color(pal.t.text),
        )
        .child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    text("Audio Tracks (Preserves All Languages)")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(
                    SegmentedControl::new(
                        &[
                            AudioMode::CopyAll.label(),
                            AudioMode::Aac192.label(),
                            AudioMode::Aac128.label(),
                            AudioMode::Opus128.label(),
                        ],
                        Some(audio_idx),
                    )
                    .width(None)
                    .on_pick(|s: &mut AppState, idx, _| {
                        s.set_audio_mode(match idx {
                            1 => AudioMode::Aac192,
                            2 => AudioMode::Aac128,
                            3 => AudioMode::Opus128,
                            _ => AudioMode::CopyAll,
                        });
                    })
                    .build(kit)
                    .key("enc-audio-segment"),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    text("Subtitles (MKV Preserves All Soft Subs & ASS Fonts)")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(
                    SegmentedControl::new(
                        &[SubtitleMode::CopyAll.label(), SubtitleMode::Drop.label()],
                        Some(sub_idx),
                    )
                    .width(None)
                    .on_pick(|s: &mut AppState, idx, _| {
                        s.set_subtitle_mode(if idx == 1 {
                            SubtitleMode::Drop
                        } else {
                            SubtitleMode::CopyAll
                        });
                    })
                    .build(kit)
                    .key("enc-subtitle-segment"),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    text("Extra Encoder Options (-x / --encopts)")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(
                    TextInput::new(&s.extra_encopts_input)
                        .placeholder(match codec {
                            TargetCodec::H264 => "e.g. ref=4:bframes=4:aq-mode=2",
                            TargetCodec::Hevc => "e.g. aq-mode=3:strong-intra-smoothing=0",
                            TargetCodec::Av1 => "e.g. enable-overlays=1:tune=0",
                            TargetCodec::Vp9 => "e.g. lag-in-frames=25",
                            TargetCodec::ProRes => "ProRes uses profile selector above",
                        })
                        .width(None)
                        .on_edit(|s: &mut AppState| &mut s.extra_encopts_input)
                        .build(kit)
                        .key("enc-extra-opts-input"),
                ),
        )
        .child(Divider::horizontal().build(kit))
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text(format!("Live {} Command Preview", backend.label()))
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(
                    Button::new("Copy CLI")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            let cmd = build_encode_preview(
                                &s.effective_config(),
                                s.tools.vaapi_device.as_deref(),
                            );
                            tx.copy(cmd);
                            s.set_banner(false, "Copied encoder command preview to clipboard.");
                        })
                        .build(kit)
                        .key("copy-cli-btn"),
                ),
        )
        .child(
            col()
                .w_full()
                .padding(space::S3)
                .radius(radius::SM)
                .fill(pal.t.bg)
                .border(pal.hair, pal.t.card_border)
                .child(
                    text(cli_preview)
                        .w_full()
                        .wrap()
                        .font(MONO_FONT)
                        .color(pal.t.text_secondary),
                ),
        );

    col().w_full().pb(SPACE_5).gap(space::S3).child(streams_card)
}

fn report_tab(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let records = s.report_records();
    let lifetime = s.lifetime_summary();

    let toolbar = row()
        .w_full()
        .justify_between()
        .center_y()
        .gap(space::S2)
        .child(
            col()
                .gap(2.0)
                .child(
                    text(if !s.session_records.is_empty() {
                        "Current Session Savings Delta"
                    } else {
                        "Saved Conversion History Delta"
                    })
                    .font(type_::LABEL)
                    .color(pal.t.text),
                )
                .child(
                    text(format!(
                        "Lifetime across {} file(s): {} -> {} (saved {}, {:.1}%)",
                        lifetime.converted_count,
                        format_bytes(lifetime.before_bytes),
                        format_bytes(lifetime.after_bytes),
                        format_bytes_signed(lifetime.saved_bytes),
                        lifetime.savings_pct
                    ))
                    .font(CAPTION_FONT)
                    .color(pal.t.text_secondary),
                ),
        )
        .child(
            row()
                .gap(space::S2)
                .child(
                    Button::new("Copy Report")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .disabled(records.is_empty())
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            tx.copy(s.build_markdown_report());
                            s.set_banner(false, "Copied Markdown savings report to clipboard.");
                        })
                        .build(kit)
                        .key("copy-report-btn"),
                )
                .child(
                    Button::new("Export MD...")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .disabled(records.is_empty())
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            let options = FileDialogOptions {
                                title: "Export Markdown Savings Report".into(),
                                directory: s.resolved_root.clone(),
                                file_name: Some("hevc-savings-report.md".into()),
                                filters: vec![("Markdown".into(), vec!["md".into()])],
                                ..Default::default()
                            };
                            tx.save_file(options, |s: &mut AppState, result, _| match result {
                                Ok(Some(path)) => s.save_report_to_path(path, false),
                                Ok(None) => {}
                                Err(e) => s.set_banner(true, format!("Save dialog error: {e}")),
                            });
                        })
                        .build(kit),
                )
                .child(
                    Button::new("Export CSV...")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .disabled(records.is_empty())
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            let options = FileDialogOptions {
                                title: "Export CSV Savings Report".into(),
                                directory: s.resolved_root.clone(),
                                file_name: Some("hevc-savings-report.csv".into()),
                                filters: vec![("CSV".into(), vec!["csv".into()])],
                                ..Default::default()
                            };
                            tx.save_file(options, |s: &mut AppState, result, _| match result {
                                Ok(Some(path)) => s.save_report_to_path(path, true),
                                Ok(None) => {}
                                Err(e) => s.set_banner(true, format!("Save dialog error: {e}")),
                            });
                        })
                        .build(kit),
                ),
        );

    if records.is_empty() {
        return col()
            .key("report-tab")
            .w_full()
            .h_full()
            .gap(space::S3)
            .child(toolbar)
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .center()
                    .padding(space::S6)
                    .gap(space::S2)
                    .radius(radius::LG)
                    .fill(pal.t.card)
                    .border(pal.hair, pal.t.card_border)
                    .child(text("No Conversions Recorded Yet").font(type_::TITLE).color(pal.t.text))
                    .child(
                        text("Once files are converted and verified, before/after byte deltas and verification checks appear here.")
                            .font(type_::BODY)
                            .color(pal.t.text_secondary),
                    ),
            );
    }

    let total_orig: u64 = records.iter().map(|r| r.orig_bytes).sum();
    let total_new: u64 = records.iter().map(|r| r.new_bytes).sum();
    let ratio = if total_orig > 0 {
        (total_new as f32 / total_orig as f32).clamp(0.02, 1.0)
    } else {
        1.0
    };
    let saved_total = total_orig as i64 - total_new as i64;
    let saved_pct = if total_orig > 0 {
        (saved_total as f64 / total_orig as f64) * 100.0
    } else {
        0.0
    };

    // Visual Before vs After comparison bar
    let visual_bar = col()
        .w_full()
        .padding(SPACE_4)
        .gap(space::S2)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text(format!(
                        "Before {}  →  After {}",
                        format_bytes(total_orig),
                        format_bytes(total_new)
                    ))
                    .font(type_::LABEL)
                    .color(pal.t.text),
                )
                .child(
                    text(format!(
                        "Saved {} (-{:.1}%)",
                        format_bytes_signed(saved_total),
                        saved_pct
                    ))
                    .font(type_::LABEL)
                    .color(pal.success),
                ),
        )
        .child(
            row()
                .w_full()
                .h(16.0)
                .radius(radius::SM)
                .fill(pal.success.alpha(0.28))
                .clip_rounded(radius::SM)
                .child(
                    el().h_full()
                        .w_frac(ratio)
                        .fill(pal.accent)
                        .radius(radius::SM),
                ),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .child(
                    text(format!(
                        "Blue = new {} footprint",
                        s.config.target_codec.label()
                    ))
                    .font(CAPTION_FONT)
                    .color(pal.accent),
                )
                .child(
                    text("Green = reclaimed storage")
                        .font(CAPTION_FONT)
                        .color(pal.success),
                ),
        );

    let mut rows_col = col().key("report-rows").w_full().gap(space::S2);
    for (idx, rec) in records.iter().rev().enumerate() {
        let item_ratio = if rec.orig_bytes > 0 {
            (rec.new_bytes as f32 / rec.orig_bytes as f32).clamp(0.03, 1.0)
        } else {
            1.0
        };
        rows_col = rows_col.child(
            col()
                .key(format!("report-row-{idx}"))
                .w_full()
                .padding(SPACE_4)
                .gap(space::S3)
                .radius(radius::MD)
                .fill(pal.t.card)
                .border(pal.hair, pal.t.card_border)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .gap(space::S2)
                        .child(
                            text(rec.file_name.clone())
                                .grow(1.0)
                                .truncate()
                                .font(type_::LABEL)
                                .color(pal.t.text),
                        )
                        .child(
                            Badge::new(format!("{} -> {}", rec.orig_codec, rec.target_codec))
                                .variant(BadgeVariant::Neutral)
                                .build(kit),
                        )
                        .child(
                            Badge::new(if rec.original_deleted {
                                "Orig Deleted"
                            } else {
                                "Orig Kept"
                            })
                            .variant(if rec.original_deleted {
                                BadgeVariant::Warning
                            } else {
                                BadgeVariant::Subtle
                            })
                            .build(kit),
                        )
                        .child(
                            Badge::new(format!(
                                "-{} ({:.1}%)",
                                format_bytes_signed(rec.saved_bytes),
                                rec.savings_pct
                            ))
                            .variant(BadgeVariant::Success)
                            .build(kit),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .h(10.0)
                        .radius(5.0)
                        .fill(pal.success.alpha(0.32))
                        .clip_rounded(5.0)
                        .child(el().h_full().w_frac(item_ratio).fill(pal.accent)),
                )
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .gap(space::S2)
                        .child(
                            text(format!(
                                "{} -> {} · RF {:.0} {} · {}",
                                format_bytes(rec.orig_bytes),
                                format_bytes(rec.new_bytes),
                                rec.rf,
                                rec.preset,
                                format_duration(rec.elapsed_secs)
                            ))
                            .font(MONO_FONT)
                            .color(pal.t.text_secondary),
                        )
                        .child(
                            text(format!("✓ {}", rec.verify_summary))
                                .truncate()
                                .font(CAPTION_FONT)
                                .color(pal.success),
                        ),
                ),
        );
    }

    col()
        .key("report-tab")
        .w_full()
        .h_full()
        .gap(space::S3)
        .child(toolbar)
        .child(visual_bar)
        .child(
            rows_col
                .scroll(ScrollSpec::default())
                .w_full()
                .grow(1.0)
                .min_h(0.0),
        )
}

fn logs_tab(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let toolbar = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(
            text(format!("Activity Log ({} lines)", s.logs.len()))
                .font(type_::LABEL)
                .color(pal.t.text),
        )
        .child(
            row()
                .gap(space::S2)
                .child(
                    Button::new("Copy Logs")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            tx.copy(s.logs.join("\n"));
                            s.set_banner(false, "Copied activity logs to clipboard.");
                        })
                        .build(kit),
                )
                .child(
                    Button::new("Clear")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut AppState| s.clear_logs())
                        .build(kit),
                ),
        );

    let mut log_col = col()
        .key("log-lines")
        .w_full()
        .padding(space::S3)
        .gap(4.0);
    for line in &s.logs {
        log_col = log_col.child(
            text(line.clone())
                .w_full()
                .wrap()
                .font(MONO_FONT)
                .color(pal.t.text_secondary),
        );
    }

    col()
        .key("logs-tab")
        .w_full()
        .h_full()
        .gap(space::S2)
        .child(toolbar)
        .child(
            log_col
                .scroll(ScrollSpec::default())
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .radius(radius::MD)
                .fill(pal.t.card)
                .border(pal.hair, pal.t.card_border),
        )
}

fn usage_color(pal: Palette, pct: f32) -> Color {
    if pct >= 85.0 {
        pal.danger
    } else if pct >= 60.0 {
        pal.warning
    } else {
        pal.success
    }
}

fn mini_meter(pal: Palette, label: &str, pct: Option<f32>, bar_color: Color) -> El {
    let val_str = match pct {
        Some(p) => format!("{label} {p:>4.1}%"),
        None => format!("{label}  N/A"),
    };
    let frac = pct.map(|p| (p / 100.0).clamp(0.0, 1.0)).unwrap_or(0.0);

    row()
        .gap(space::S2)
        .center_y()
        .child(text(val_str).font(MONO_FONT).color(pal.t.text))
        .child(
            row()
                .w(56.0)
                .h(7.0)
                .radius(3.5)
                .fill(pal.t.bg)
                .border(pal.hair, pal.t.card_border)
                .clip_rounded(3.5)
                .child(el().h_full().w_frac(frac).fill(bar_color)),
        )
}

fn bottom_status_bar(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let st = &s.system_stats;
    let cpu_col = usage_color(pal, st.cpu_pct);
    let gpu_pct = st.gpu_pct();
    let gpu_col = gpu_pct
        .map(|p| usage_color(pal, p))
        .unwrap_or(pal.t.text_secondary);

    let mut left_group = row()
        .gap(SPACE_4)
        .center_y()
        .child(mini_meter(pal, "CPU", Some(st.cpu_pct), cpu_col))
        .child(mini_meter(pal, "GPU", gpu_pct, gpu_col));

    if let Some(ref g) = st.gpu {
        let mut extras = Vec::new();
        if let (Some(u), Some(t)) = (g.vram_used_bytes, g.vram_total_bytes) {
            if t > 0 {
                extras.push(format!("VRAM {} / {}", format_bytes(u), format_bytes(t)));
            }
        }
        if let Some(tc) = g.temp_c {
            extras.push(format!("{tc:.0}°C"));
        }
        if let Some(pw) = g.power_watts {
            extras.push(format!("{pw:.0} W"));
        }
        if !extras.is_empty() {
            left_group = left_group.child(
                text(extras.join(" · "))
                    .font(CAPTION_FONT)
                    .color(pal.t.text_secondary),
            );
        }
    }

    if st.ram_total_bytes > 0 {
        left_group = left_group.child(
            text(format!(
                "RAM {} / {}",
                format_bytes(st.ram_used_bytes),
                format_bytes(st.ram_total_bytes)
            ))
            .font(CAPTION_FONT)
            .color(pal.t.text_secondary),
        );
    }

    let on_stats = s.tab == ActiveTab::Stats;
    let stats_btn = Button::new(if on_stats {
        "Stats Page (Active)"
    } else {
        "System Stats"
    })
    .variant(if on_stats {
        ButtonVariant::Contrast
    } else {
        ButtonVariant::Outline
    })
    .control_size(ControlSize::Small)
    .on_press(|s: &mut AppState| {
        s.tab = if s.tab == ActiveTab::Stats {
            ActiveTab::Queue
        } else {
            ActiveTab::Stats
        };
    })
    .build(kit)
    .key("stats-bar-btn");

    let right_group = row()
        .gap(space::S2)
        .center_y()
        .child(
            text(format!(
                "{} · {}",
                s.config.backend.label(),
                s.config.encoder_detail()
            ))
            .font(CAPTION_FONT)
            .color(pal.t.text_secondary),
        )
        .child(stats_btn);

    row()
        .key("bottom-status-bar")
        .w_full()
        .h(40.0)
        .px(SPACE_4)
        .justify_between()
        .center_y()
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(left_group)
        .child(right_group)
}

fn history_spark_bars(
    pal: Palette,
    history: &std::collections::VecDeque<f32>,
    bar_color: Color,
) -> El {
    let slots = 36usize;
    let mut bars = row()
        .w_full()
        .h(72.0)
        .px(space::S2)
        .py(space::S1)
        .gap(3.0)
        .items_end()
        .radius(radius::SM)
        .fill(pal.t.bg)
        .border(pal.hair, pal.t.card_border);

    let len = history.len();
    let pad = slots.saturating_sub(len);
    for _ in 0..pad {
        bars = bars.child(
            el().grow(1.0)
                .h(3.0)
                .radius(2.0)
                .fill(pal.t.card_border.alpha(0.35)),
        );
    }
    let skip = len.saturating_sub(slots);
    for &pct in history.iter().skip(skip) {
        let h = ((pct / 100.0).clamp(0.04, 1.0) * 60.0).max(3.0);
        bars = bars.child(
            el().grow(1.0)
                .h(h)
                .radius(2.0)
                .fill(bar_color),
        );
    }
    bars
}

fn stats_tab(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let st = &s.system_stats;
    let cpu_col = usage_color(pal, st.cpu_pct);
    let ram_pct = st.ram_pct();

    let header = row()
        .w_full()
        .justify_between()
        .center_y()
        .gap(space::S2)
        .child(
            col()
                .gap(2.0)
                .child(
                    text("System Telemetry & Live Utilization")
                        .font(type_::LABEL)
                        .color(pal.t.text),
                )
                .child(
                    text("Live 1s sampling of host CPU, system memory, and GPU hardware sensors.")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                ),
        )
        .child(
            Button::new("Back to Queue")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut AppState| s.tab = ActiveTab::Queue)
                .build(kit)
                .key("stats-back-btn"),
        );

    // CPU Card
    let cpu_badges = row()
        .gap(space::S2)
        .center_y()
        .child(Badge::new("CPU").variant(BadgeVariant::Accent).build(kit))
        .child(
            Badge::new(format!("{} threads", st.cpu_threads))
                .variant(BadgeVariant::Neutral)
                .build(kit),
        )
        .child(
            Badge::new(format!("RAM {:.0}%", ram_pct))
                .variant(BadgeVariant::Neutral)
                .build(kit),
        );

    let cpu_card = col()
        .key("stats-cpu-card")
        .grow(1.0)
        .min_w(0.0)
        .padding(SPACE_4)
        .gap(space::S3)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .gap(space::S2)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(text("CPU Utilization").font(type_::LABEL).color(pal.t.text))
                        .child(
                            text(st.cpu_model.clone())
                                .truncate()
                                .font(CAPTION_FONT)
                                .color(pal.t.text_secondary),
                        ),
                )
                .child(
                    text(format!("{:.1}%", st.cpu_pct))
                        .font(KPI_VALUE_FONT)
                        .color(cpu_col),
                ),
        )
        .child(cpu_badges)
        .child(
            Progress::new(Some((st.cpu_pct / 100.0).clamp(0.0, 1.0)))
                .label("Aggregate CPU Load")
                .show_value()
                .build(kit),
        )
        .child(
            col()
                .w_full()
                .gap(space::S1)
                .child(
                    text("Recent CPU History (1s intervals)")
                        .font(CAPTION_FONT)
                        .color(pal.t.text_secondary),
                )
                .child(history_spark_bars(pal, &st.cpu_history, pal.accent)),
        )
        .child(Divider::horizontal().build(kit))
        .child(
            Progress::new(Some((ram_pct / 100.0).clamp(0.0, 1.0)))
                .label(format!(
                    "System RAM ({} / {})",
                    format_bytes(st.ram_used_bytes),
                    format_bytes(st.ram_total_bytes)
                ))
                .show_value()
                .build(kit),
        );

    // GPU Card
    let gpu_card = if let Some(ref g) = st.gpu {
        let g_pct = g.usage_pct.unwrap_or(0.0);
        let g_col = usage_color(pal, g_pct);

        let mut badges = row().gap(space::S2).center_y().child(
            Badge::new(g.vendor.clone())
                .variant(BadgeVariant::Accent)
                .build(kit),
        );
        if let Some(tc) = g.temp_c {
            badges = badges.child(
                Badge::new(format!("{tc:.0}°C"))
                    .variant(if tc >= 85.0 {
                        BadgeVariant::Danger
                    } else if tc >= 72.0 {
                        BadgeVariant::Warning
                    } else {
                        BadgeVariant::Neutral
                    })
                    .build(kit),
            );
        }
        if let Some(pw) = g.power_watts {
            badges = badges.child(
                Badge::new(format!("{pw:.0} W"))
                    .variant(BadgeVariant::Neutral)
                    .build(kit),
            );
        }

        let mut card = col()
            .key("stats-gpu-card")
            .grow(1.0)
            .min_w(0.0)
            .padding(SPACE_4)
            .gap(space::S3)
            .radius(radius::MD)
            .fill(pal.t.card)
            .border(pal.hair, pal.t.card_border)
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(
                        col()
                            .gap(2.0)
                            .child(text("GPU Utilization").font(type_::LABEL).color(pal.t.text))
                            .child(
                                text(g.name.clone())
                                    .truncate()
                                    .font(CAPTION_FONT)
                                    .color(pal.t.text_secondary),
                            ),
                    )
                    .child(
                        text(match g.usage_pct {
                            Some(p) => format!("{p:.1}%"),
                            None => "N/A".to_string(),
                        })
                        .font(KPI_VALUE_FONT)
                        .color(g_col),
                    ),
            )
            .child(badges)
            .child(
                Progress::new(Some((g_pct / 100.0).clamp(0.0, 1.0)))
                    .label("GPU Engine Busy")
                    .show_value()
                    .build(kit),
            )
            .child(
                col()
                    .w_full()
                    .gap(space::S1)
                    .child(
                        text("Recent GPU History (1s intervals)")
                            .font(CAPTION_FONT)
                            .color(pal.t.text_secondary),
                    )
                    .child(history_spark_bars(pal, &st.gpu_history, pal.success)),
            );

        if let (Some(v_used), Some(v_total)) = (g.vram_used_bytes, g.vram_total_bytes) {
            if v_total > 0 {
                let v_frac = (v_used as f64 / v_total as f64).clamp(0.0, 1.0) as f32;
                card = card.child(Divider::horizontal().build(kit)).child(
                    Progress::new(Some(v_frac))
                        .label(format!(
                            "GPU VRAM ({} / {})",
                            format_bytes(v_used),
                            format_bytes(v_total)
                        ))
                        .show_value()
                        .build(kit),
                );
            }
        }
        card
    } else {
        col()
            .key("stats-gpu-card")
            .grow(1.0)
            .min_w(0.0)
            .padding(SPACE_4)
            .gap(space::S2)
            .radius(radius::MD)
            .fill(pal.t.card)
            .border(pal.hair, pal.t.card_border)
            .child(text("GPU Utilization").font(type_::LABEL).color(pal.t.text))
            .child(
                text("No DRM sysfs (`gpu_busy_percent`) or `nvidia-smi` telemetry sensor detected on this host.")
                    .w_full()
                    .wrap()
                    .font(type_::BODY)
                    .color(pal.t.text_secondary),
            )
    };

    // Active Encoder Target summary card
    let pipeline_card = col()
        .w_full()
        .padding(SPACE_4)
        .gap(space::S2)
        .radius(radius::MD)
        .fill(pal.t.card)
        .border(pal.hair, pal.t.card_border)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Active Encoding Hardware Target")
                        .font(type_::LABEL)
                        .color(pal.t.text),
                )
                .child(
                    Badge::new(if s.config.backend.is_gpu() {
                        "GPU Accelerated"
                    } else {
                        "CPU Software"
                    })
                    .variant(if s.config.backend.is_gpu() {
                        BadgeVariant::Success
                    } else {
                        BadgeVariant::Accent
                    })
                    .build(kit),
                ),
        )
        .child(
            text(format!(
                "Backend: {} · Encoder: {} · Container: {} · {} {:.1}",
                s.config.backend.long_label(),
                s.config.active_encoder_name(),
                s.config.container.label(),
                s.config.quality_metric_label(),
                s.config.rf
            ))
            .font(MONO_FONT)
            .color(pal.t.text_secondary),
        );

    let scroll_inner = col()
        .w_full()
        .pb(SPACE_5)
        .gap(space::S3)
        .child(
            row()
                .w_full()
                .gap(space::S3)
                .child(cpu_card)
                .child(gpu_card),
        )
        .child(pipeline_card);

    col()
        .key("stats-tab")
        .w_full()
        .h_full()
        .gap(space::S3)
        .child(header)
        .child(
            scroll_inner
                .scroll(ScrollSpec::default())
                .w_full()
                .grow(1.0)
                .min_h(0.0),
        )
}

fn confirm_delete_modal(s: &AppState, kit: &Kit, pal: Palette) -> El {
    let count = s.selected_convertible_count();
    let bytes = s.selected_convertible_bytes();
    let verify_desc = match s.config.verify_mode {
        VerifyMode::StandardProbe => format!(
            "ffprobe check ({} stream, non-zero dimensions, duration match, audio preserved)",
            s.config.target_codec.label()
        ),
        VerifyMode::DeepDecode => {
            "ffprobe metadata check + ffmpeg bitstream decode check + destination copy byte-size match"
                .to_string()
        }
    };

    let dialog = col()
        .key("confirm-delete-dialog")
        .role("dialog")
        .label("Confirm Original Deletion After Verification")
        .modal(true, |s: &mut AppState| s.confirm_delete_modal = false)
        .w(540.0)
        .padding(SPACE_5)
        .gap(SPACE_4)
        .radius(radius::LG)
        .fill(pal.t.card)
        .border(pal.hair, pal.danger.alpha(0.6))
        .child(
            text("Confirm Verified Delete Mode")
                .font(type_::TITLE)
                .color(pal.t.text),
        )
        .child(
            text(format!(
                "You are about to convert {count} file(s) ({}) to {} ({}) with Delete After Verify enabled.",
                format_bytes(bytes),
                s.config.target_codec.label(),
                s.config.encoder_detail()
            ))
            .w_full()
            .wrap()
            .font(type_::BODY)
            .color(pal.t.text),
        )
        .child(
            Callout::new()
                .variant(CalloutVariant::Warning)
                .title("Safety checks before any original is deleted")
                .description(format!(
                    "Each encode must pass {verify_desc} and save at least {:.0}%. If any check fails, the original is left untouched.",
                    s.config.min_savings_pct
                ))
                .build(kit),
        )
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(space::S2)
                .child(spacer())
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .on_press(|s: &mut AppState| s.confirm_delete_modal = false)
                        .build(kit)
                        .key("confirm-delete-cancel"),
                )
                .child(
                    Button::new("Keep Originals Instead")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .on_press(|s: &mut AppState| {
                            s.set_original_policy(OriginalPolicy::KeepOriginal);
                            s.start_conversion_now();
                        })
                        .build(kit)
                        .key("confirm-keep-instead"),
                )
                .child(
                    Button::new("Verify & Delete Originals")
                        .variant(ButtonVariant::Danger)
                        .control_size(ControlSize::Regular)
                        .on_press(|s: &mut AppState| s.start_conversion_now())
                        .build(kit)
                        .key("confirm-delete-proceed"),
                ),
        );

    el().key("confirm-delete-backdrop")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(Color::BLACK.alpha(0.5))
        .child(dialog)
}
