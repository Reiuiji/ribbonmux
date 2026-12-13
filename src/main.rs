//! RibbonMux desktop application entry point, demo scenes, and headless Rune UI tests.

#![forbid(unsafe_code)]

mod media;
mod state;
mod stats;
mod views;

use rune::{App, AppSpec, ColorScheme};
use state::{ActiveTab, AppState};
use views::view;

fn main() {
    let spec = AppSpec::<AppState> {
        scenes: &[
            ("default", |s| *s = AppState::demo_state()),
            ("encoding", |s| {
                *s = AppState::demo_state();
                s.tab = ActiveTab::Encoding;
            }),
            ("encoding-av1", |s| {
                *s = AppState::demo_state();
                s.tab = ActiveTab::Encoding;
                s.set_target_codec(crate::media::TargetCodec::Av1);
            }),
            ("encoding-gpu", |s| {
                *s = AppState::demo_state();
                s.tab = ActiveTab::Encoding;
                s.set_backend(crate::media::EncodeBackend::FfmpegVaapi);
                s.set_target_codec(crate::media::TargetCodec::Av1);
            }),
            ("encoding-nvenc", |s| {
                *s = AppState::demo_state();
                s.tab = ActiveTab::Encoding;
                s.set_backend(crate::media::EncodeBackend::FfmpegNvenc);
                s.set_target_codec(crate::media::TargetCodec::Hevc);
            }),
            ("report", |s| {
                *s = AppState::demo_state();
                s.tab = ActiveTab::Report;
            }),
            ("stats", |s| {
                *s = AppState::demo_state();
                s.tab = ActiveTab::Stats;
            }),
            ("light", |s| {
                *s = AppState::demo_state();
                s.appearance = ColorScheme::Light;
            }),
        ],
        ..AppSpec::new(
            "RibbonMux — Video Converter",
            (1180.0, 760.0),
            AppState::default,
            view,
        )
    };

    rune::set_app_id("dev.reiuiji.ribbonmux");
    let app = App::new(spec).color_scheme(state::load_saved_appearance());
    let handle = app.handle();
    app.init(move || AppState::load_live(Some(handle)))
        .on_open_files(|s, files, _| {
            if let Some(first) = files.first() {
                s.set_target_dir(first.clone());
                s.start_analyze();
            }
        })
        .run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{OriginalPolicy, TargetCodec};
    use crate::state::ItemStatus;
    use rune::{Env, Runtime};

    fn find_by_label(rt: &Runtime<AppState>, label: &str) -> (f32, f32) {
        let tree = rt.accessibility_tree();
        let (_, node) = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label))
            .unwrap_or_else(|| panic!("missing accessible node with label '{label}'"));
        let r = node
            .bounds()
            .unwrap_or_else(|| panic!("node '{label}' has no bounds"));
        (((r.x0 + r.x1) * 0.5) as f32, ((r.y0 + r.y1) * 0.5) as f32)
    }

    #[test]
    fn headless_tabs_and_delete_confirmation_modal() {
        let mut rt = Runtime::new(
            AppState::demo_state(),
            view,
            (1180.0, 760.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(rt.state.tab, ActiveTab::Queue);
        assert!(rt.find("queue-tab").is_some());
        assert!(rt.find("dir-row-Season 1").is_some());
        assert!(rt.find("dir-row-Season 2").is_some());
        assert!(rt.find("media-row-0").is_some());

        // Collapse Season 1 folder -> hides Season 1 children, keeps Season 2 visible
        let (d1x, d1y) = rt.find("dir-toggle-Season 1").expect("Season 1 folder toggle");
        rt.pointer_down(d1x, d1y);
        rt.pointer_up(d1x, d1y);
        rt.frame(0.0);
        assert!(rt.find("media-row-0").is_none());
        assert!(rt.find("media-row-1").is_none());
        assert!(rt.find("media-row-2").is_some());

        // Expand Season 1 back
        let (d1x, d1y) = rt.find("dir-toggle-Season 1").expect("Season 1 folder toggle");
        rt.pointer_down(d1x, d1y);
        rt.pointer_up(d1x, d1y);
        rt.frame(0.0);
        assert!(rt.find("media-row-0").is_some());

        // Switch Conversion I/O mode to In-Place
        let (ipx, ipy) = find_by_label(&rt, "In-Place");
        rt.pointer_down(ipx, ipy);
        rt.pointer_up(ipx, ipy);
        rt.frame(0.0);
        assert_eq!(rt.state.config.staging_mode, crate::media::StagingMode::InPlace);

        // Switch to Savings Report tab
        let (rx, ry) = find_by_label(&rt, "Savings Report");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(0.0);
        assert_eq!(rt.state.tab, ActiveTab::Report);
        assert!(rt.find("report-tab").is_some());
        assert!(rt.find("report-row-0").is_some());

        // Switch to Logs tab
        let (lx, ly) = find_by_label(&rt, "Logs");
        rt.pointer_down(lx, ly);
        rt.pointer_up(lx, ly);
        rt.frame(0.0);
        assert_eq!(rt.state.tab, ActiveTab::Logs);
        assert!(rt.find("logs-tab").is_some());

        // Select "Delete Verified" policy -> clicking start must open confirmation modal
        let (dx, dy) = find_by_label(&rt, "Delete Verified");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(0.0);
        assert_eq!(
            rt.state.config.original_policy,
            OriginalPolicy::DeleteAfterVerify
        );

        let (sx, sy) = rt
            .find("start-convert-btn")
            .expect("start convert button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.0);
        assert!(rt.state.confirm_delete_modal);
        assert!(rt.find("confirm-delete-dialog").is_some());

        // Cancel closes modal without deleting anything
        let (cx, cy) = rt
            .find("confirm-delete-cancel")
            .expect("cancel modal button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(0.0);
        assert!(!rt.state.confirm_delete_modal);

        // Switch to Encoding Options tab and verify HandBrake-style presets + sub-tabs
        let (ex, ey) = find_by_label(&rt, "Encoding Options");
        rt.pointer_down(ex, ey);
        rt.pointer_up(ex, ey);
        rt.frame(0.0);
        assert_eq!(rt.state.tab, ActiveTab::Encoding);
        assert!(rt.find("encoding-tab").is_some());
        assert!(rt.find("preset-card-archival").is_some());
        assert!(rt.find("preset-card-general").is_some());
        assert!(rt.find("preset-card-streaming").is_some());

        // Click Streaming / Mobile preset card -> 8-bit Main, MP4, CRF 27, Medium
        let (smx, smy) = rt
            .find("preset-card-streaming")
            .expect("Streaming / Mobile preset card");
        rt.pointer_down(smx, smy);
        rt.pointer_up(smx, smy);
        rt.frame(0.0);
        assert_eq!(rt.state.config.bit_depth, crate::media::BitDepth::Bit8);
        assert_eq!(rt.state.config.profile, crate::media::EncoderProfile::Main);
        assert_eq!(rt.state.config.container, crate::media::ContainerFormat::Mp4);
        assert!((rt.state.config.rf - 27.0).abs() < 0.01);

        // Click Archival / Master preset card -> 10-bit, Slow, MKV, CRF 19
        let (arx, ary) = rt
            .find("preset-card-archival")
            .expect("Archival / Master preset card");
        rt.pointer_down(arx, ary);
        rt.pointer_up(arx, ary);
        rt.frame(0.0);
        assert_eq!(rt.state.config.bit_depth, crate::media::BitDepth::Bit10);
        assert_eq!(rt.state.config.preset, crate::media::EncoderPreset::Slow);
        assert!((rt.state.config.rf - 19.0).abs() < 0.01);

        // Switch through Dimensions & Filters sub-tab and Audio, Subtitles & CLI sub-tab
        let (dtx, dty) = find_by_label(&rt, "Dimensions & Filters");
        rt.pointer_down(dtx, dty);
        rt.pointer_up(dtx, dty);
        rt.frame(0.0);
        assert!(rt.find("enc-dimensions-card").is_some());

        let (atx, aty) = find_by_label(&rt, "Audio, Subtitles & CLI");
        rt.pointer_down(atx, aty);
        rt.pointer_up(atx, aty);
        rt.frame(0.0);
        assert!(rt.find("enc-audio-subs-card").is_some());

        // Return to Video & Codec sub-tab for codec switching checks
        let (vtx, vty) = find_by_label(&rt, "Video & Codec");
        rt.pointer_down(vtx, vty);
        rt.pointer_up(vtx, vty);
        rt.frame(0.0);

        // Switching Encoding Medium to AV1 updates RF default to 28, shows AV1 grain control, and reclassifies HEVC items
        let (ax, ay) = find_by_label(&rt, "AV1");
        rt.pointer_down(ax, ay);
        rt.pointer_up(ax, ay);
        rt.frame(0.0);
        assert_eq!(rt.state.config.target_codec, TargetCodec::Av1);
        assert!((rt.state.config.rf - 28.0).abs() < 0.01);
        assert_eq!(rt.state.items[2].status, ItemStatus::Convertible);
        assert!(rt.state.items[2].selected);
        assert!(rt.find("enc-av1-grain-segment").is_some());

        // Switching Encoding Medium to H.264 updates RF default to 20, switches to 8-bit, and hides AV1 grain
        let (hx, hy) = find_by_label(&rt, "H.264");
        rt.pointer_down(hx, hy);
        rt.pointer_up(hx, hy);
        rt.frame(0.0);
        assert_eq!(rt.state.config.target_codec, TargetCodec::H264);
        assert_eq!(rt.state.config.bit_depth, crate::media::BitDepth::Bit8);
        assert!((rt.state.config.rf - 20.0).abs() < 0.01);
        assert_eq!(rt.state.items[1].status, ItemStatus::AlreadyEfficient);
        assert!(!rt.state.items[1].selected);
        assert!(rt.find("enc-av1-grain-segment").is_none());

        // Switching Encoder Engine to VAAPI activates AMD/Intel VAAPI & adapts quality scale
        let (gx, gy) = find_by_label(&rt, "VAAPI");
        rt.pointer_down(gx, gy);
        rt.pointer_up(gx, gy);
        rt.frame(0.0);
        assert_eq!(rt.state.config.backend, crate::media::EncodeBackend::FfmpegVaapi);
        assert!((rt.state.config.rf - 24.0).abs() < 0.01);
        assert!(rt.find("enc-full-preset-segment").is_none());

        // Switching Encoder Engine to NVENC activates NVIDIA NVENC & exposes p1-p7 speed presets
        let (nx, ny) = find_by_label(&rt, "NVENC");
        rt.pointer_down(nx, ny);
        rt.pointer_up(nx, ny);
        rt.frame(0.0);
        assert_eq!(rt.state.config.backend, crate::media::EncodeBackend::FfmpegNvenc);
        assert!((rt.state.config.rf - 24.0).abs() < 0.01);
        assert!(rt.find("enc-full-preset-segment").is_some());
        // Clicking System Stats on the bottom bar opens the live CPU/GPU Stats page
        assert!(rt.find("bottom-status-bar").is_some());
        let (stx, sty) = rt.find("stats-bar-btn").expect("bottom bar stats button");
        rt.pointer_down(stx, sty);
        rt.pointer_up(stx, sty);
        rt.frame(0.0);
        assert_eq!(rt.state.tab, ActiveTab::Stats);
        assert!(rt.find("stats-tab").is_some());
        assert!(rt.find("stats-cpu-card").is_some());
        assert!(rt.find("stats-gpu-card").is_some());
    }
}
