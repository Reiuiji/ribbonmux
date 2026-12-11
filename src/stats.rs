//! Lightweight, zero-unsafe Linux system telemetry reader (CPU %, RAM, AMD/Intel DRM sysfs GPU %,
//! VRAM, temperature, power draw, and NVIDIA `nvidia-smi` fallback) with rolling history buffers.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const HISTORY_CAPACITY: usize = 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Default)]
pub struct GpuTelemetry {
    pub name: String,
    pub vendor: String,
    pub usage_pct: Option<f32>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub temp_c: Option<f32>,
    pub power_watts: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct SystemStats {
    pub cpu_pct: f32,
    pub cpu_model: String,
    pub cpu_threads: usize,
    pub ram_used_bytes: u64,
    pub ram_total_bytes: u64,
    pub gpu: Option<GpuTelemetry>,
    pub cpu_history: VecDeque<f32>,
    pub gpu_history: VecDeque<f32>,
}

impl Default for SystemStats {
    fn default() -> Self {
        Self {
            cpu_pct: 0.0,
            cpu_model: "CPU".to_string(),
            cpu_threads: std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
            ram_used_bytes: 0,
            ram_total_bytes: 0,
            gpu: None,
            cpu_history: VecDeque::with_capacity(HISTORY_CAPACITY),
            gpu_history: VecDeque::with_capacity(HISTORY_CAPACITY),
        }
    }
}

impl SystemStats {
    pub fn push_sample(&mut self, cpu_pct: f32, gpu_pct: Option<f32>) {
        self.cpu_pct = cpu_pct.clamp(0.0, 100.0);
        push_bounded(&mut self.cpu_history, self.cpu_pct);
        if let Some(gp) = gpu_pct {
            push_bounded(&mut self.gpu_history, gp.clamp(0.0, 100.0));
        }
    }

    pub fn gpu_pct(&self) -> Option<f32> {
        self.gpu.as_ref().and_then(|g| g.usage_pct)
    }

    pub fn ram_pct(&self) -> f32 {
        if self.ram_total_bytes > 0 {
            ((self.ram_used_bytes as f64 / self.ram_total_bytes as f64) * 100.0)
                .clamp(0.0, 100.0) as f32
        } else {
            0.0
        }
    }

    pub fn demo_stats() -> Self {
        let cpu_hist: Vec<f32> = vec![
            18.0, 22.0, 25.0, 31.0, 29.0, 34.0, 42.0, 38.0, 46.0, 52.0, 48.0, 44.0, 39.0, 35.0,
            41.0, 47.0, 54.0, 58.0, 51.0, 46.0, 43.0, 39.0, 36.0, 38.0, 42.0, 45.0, 49.0, 44.0,
            37.0, 34.0, 31.0, 28.0, 33.0, 36.0, 39.0, 37.5,
        ];
        let gpu_hist: Vec<f32> = vec![
            12.0, 14.0, 19.0, 42.0, 68.0, 74.0, 78.0, 81.0, 79.0, 76.0, 82.0, 85.0, 80.0, 77.0,
            79.0, 84.0, 88.0, 86.0, 83.0, 79.0, 75.0, 72.0, 76.0, 81.0, 84.0, 82.0, 78.0, 74.0,
            71.0, 69.0, 73.0, 77.0, 80.0, 76.0, 74.0, 72.0,
        ];
        Self {
            cpu_pct: 37.5,
            cpu_model: "AMD Ryzen 9 9950X 16-Core Processor".to_string(),
            cpu_threads: 32,
            ram_used_bytes: 34_896_609_280,
            ram_total_bytes: 134_946_115_584,
            gpu: Some(GpuTelemetry {
                name: "AMD Radeon RX 9070 XT".to_string(),
                vendor: "AMD".to_string(),
                usage_pct: Some(72.0),
                vram_used_bytes: 3_583_213_568_u64.into(),
                vram_total_bytes: 17_095_983_104_u64.into(),
                temp_c: Some(54.0),
                power_watts: Some(142.0),
            }),
            cpu_history: cpu_hist.into_iter().collect(),
            gpu_history: gpu_hist.into_iter().collect(),
        }
    }
}

fn push_bounded(buf: &mut VecDeque<f32>, val: f32) {
    if buf.len() >= HISTORY_CAPACITY {
        buf.pop_front();
    }
    buf.push_back(val);
}

#[derive(Debug, Clone)]
enum GpuSource {
    DrmSysfs {
        device_dir: PathBuf,
        name: String,
        vendor: String,
    },
    NvidiaSmi {
        cmd: Vec<String>,
        name: String,
    },
    None,
}

pub struct TelemetryReader {
    prev_cpu: Option<CpuTimes>,
    cpu_model: String,
    cpu_threads: usize,
    gpu_source: GpuSource,
}

impl TelemetryReader {
    pub fn new(preferred_gpu_name: Option<String>, has_nvenc: bool) -> Self {
        let cpu_model = read_cpu_model().unwrap_or_else(|| "CPU".to_string());
        let cpu_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let prev_cpu = read_proc_stat_times();
        let gpu_source = detect_gpu_source(preferred_gpu_name, has_nvenc);

        Self {
            prev_cpu,
            cpu_model,
            cpu_threads,
            gpu_source,
        }
    }

    pub fn sample_into(&mut self, stats: &mut SystemStats) {
        stats.cpu_model = self.cpu_model.clone();
        stats.cpu_threads = self.cpu_threads;

        let cpu_pct = if let Some(now) = read_proc_stat_times() {
            let pct = match self.prev_cpu {
                Some(prev) => compute_cpu_pct(prev, now),
                None => 0.0,
            };
            self.prev_cpu = Some(now);
            pct
        } else {
            stats.cpu_pct
        };

        if let Some((used, total)) = read_meminfo_bytes() {
            stats.ram_used_bytes = used;
            stats.ram_total_bytes = total;
        }

        let gpu = match &self.gpu_source {
            GpuSource::DrmSysfs {
                device_dir,
                name,
                vendor,
            } => Some(read_drm_sysfs_gpu(device_dir, name, vendor)),
            GpuSource::NvidiaSmi { cmd, name } => read_nvidia_smi_gpu(cmd, name),
            GpuSource::None => None,
        };
        let gpu_pct = gpu.as_ref().and_then(|g| g.usage_pct);
        stats.gpu = gpu;
        stats.push_sample(cpu_pct, gpu_pct);
    }
}

pub fn parse_proc_stat_line(line: &str) -> Option<CpuTimes> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "cpu" {
        return None;
    }
    let nums: Vec<u64> = parts.filter_map(|p| p.parse::<u64>().ok()).collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3].saturating_add(*nums.get(4).unwrap_or(&0));
    let total: u64 = nums.iter().copied().sum();
    Some(CpuTimes { idle, total })
}

pub fn compute_cpu_pct(prev: CpuTimes, cur: CpuTimes) -> f32 {
    let total_delta = cur.total.saturating_sub(prev.total);
    if total_delta == 0 {
        return 0.0;
    }
    let idle_delta = cur.idle.saturating_sub(prev.idle);
    let busy = total_delta.saturating_sub(idle_delta);
    ((busy as f64 / total_delta as f64) * 100.0).clamp(0.0, 100.0) as f32
}

fn read_proc_stat_times() -> Option<CpuTimes> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let first = text.lines().next()?;
    parse_proc_stat_line(first)
}

fn read_cpu_model() -> Option<String> {
    let text = fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim() == "model name" {
                let model = v.trim();
                if !model.is_empty() {
                    return Some(model.to_string());
                }
            }
        }
    }
    None
}

pub fn parse_meminfo_bytes(content: &str) -> Option<(u64, u64)> {
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        }
    }
    let total = total_kb? * 1024;
    let avail = avail_kb.unwrap_or(0) * 1024;
    Some((total.saturating_sub(avail), total))
}

fn read_meminfo_bytes() -> Option<(u64, u64)> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    parse_meminfo_bytes(&text)
}

fn detect_gpu_source(preferred_name: Option<String>, has_nvenc: bool) -> GpuSource {
    // 1) Check Linux DRM sysfs (works natively for AMD amdgpu and some Intel drivers)
    if let Ok(entries) = fs::read_dir("/sys/class/drm") {
        let mut cards: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("card") && !n.contains('-'))
            })
            .collect();
        cards.sort();

        for card in cards {
            let dev = card.join("device");
            if dev.join("gpu_busy_percent").is_file() {
                let vendor_hex = fs::read_to_string(dev.join("vendor"))
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                let vendor = match vendor_hex.as_str() {
                    "0x1002" => "AMD",
                    "0x8086" => "Intel",
                    "0x10de" => "NVIDIA",
                    _ => "GPU",
                }
                .to_string();
                let name = preferred_name
                    .clone()
                    .unwrap_or_else(|| format!("{vendor} GPU"));
                return GpuSource::DrmSysfs {
                    device_dir: dev,
                    name,
                    vendor,
                };
            }
        }
    }

    // 2) Fallback to NVIDIA nvidia-smi if present
    if has_nvenc || find_nvidia_smi().is_some() {
        if let Some(cmd) = find_nvidia_smi() {
            let name = preferred_name.unwrap_or_else(|| "NVIDIA GPU".to_string());
            return GpuSource::NvidiaSmi { cmd, name };
        }
    }

    GpuSource::None
}

fn find_nvidia_smi() -> Option<Vec<String>> {
    for candidate in [
        vec!["nvidia-smi".to_string()],
        vec!["distrobox-host-exec".to_string(), "nvidia-smi".to_string()],
    ] {
        if let Some((prog, prefix)) = candidate.split_first() {
            if Command::new(prog)
                .args(prefix)
                .args(["--query-gpu=name", "--format=csv,noheader"])
                .output()
                .is_ok_and(|o| o.status.success())
            {
                return Some(candidate);
            }
        }
    }
    None
}

fn read_u64_file(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

fn read_drm_sysfs_gpu(device_dir: &Path, name: &str, vendor: &str) -> GpuTelemetry {
    let usage_pct = read_u64_file(&device_dir.join("gpu_busy_percent")).map(|v| v as f32);
    let vram_used_bytes = read_u64_file(&device_dir.join("mem_info_vram_used"));
    let vram_total_bytes = read_u64_file(&device_dir.join("mem_info_vram_total"));

    let mut temp_c = None;
    let mut power_watts = None;
    if let Ok(hwmons) = fs::read_dir(device_dir.join("hwmon")) {
        for entry in hwmons.flatten() {
            let hw = entry.path();
            if temp_c.is_none() {
                if let Some(millic) = read_u64_file(&hw.join("temp1_input")) {
                    temp_c = Some(millic as f32 / 1000.0);
                }
            }
            if power_watts.is_none() {
                if let Some(microw) = read_u64_file(&hw.join("power1_average"))
                    .or_else(|| read_u64_file(&hw.join("power1_input")))
                {
                    power_watts = Some(microw as f32 / 1_000_000.0);
                }
            }
        }
    }

    GpuTelemetry {
        name: name.to_string(),
        vendor: vendor.to_string(),
        usage_pct,
        vram_used_bytes,
        vram_total_bytes,
        temp_c,
        power_watts,
    }
}

pub fn parse_nvidia_smi_csv(line: &str, fallback_name: &str) -> Option<GpuTelemetry> {
    // Expected: utilization.gpu, memory.used (MiB), memory.total (MiB), temperature.gpu, power.draw (W)
    let cols: Vec<&str> = line.split(',').map(str::trim).collect();
    if cols.len() < 4 {
        return None;
    }
    let usage_pct = cols[0].parse::<f32>().ok();
    let vram_used_bytes = cols[1].parse::<u64>().ok().map(|m| m * 1024 * 1024);
    let vram_total_bytes = cols[2].parse::<u64>().ok().map(|m| m * 1024 * 1024);
    let temp_c = cols[3].parse::<f32>().ok();
    let power_watts = cols.get(4).and_then(|s| s.parse::<f32>().ok());

    Some(GpuTelemetry {
        name: fallback_name.to_string(),
        vendor: "NVIDIA".to_string(),
        usage_pct,
        vram_used_bytes,
        vram_total_bytes,
        temp_c,
        power_watts,
    })
}

fn read_nvidia_smi_gpu(cmd: &[String], name: &str) -> Option<GpuTelemetry> {
    let (prog, prefix) = cmd.split_first()?;
    let out = Command::new(prog)
        .args(prefix)
        .args([
            "--query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| !l.trim().is_empty())?
        .to_string();
    parse_nvidia_smi_csv(&line, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_and_computes_cpu_pct() {
        let t1 = parse_proc_stat_line("cpu  100 0 50 850 0 0 0 0 0 0").unwrap();
        let t2 = parse_proc_stat_line("cpu  140 0 60 900 0 0 0 0 0 0").unwrap();
        // total delta = 100, idle delta = 50 -> 50% busy
        let pct = compute_cpu_pct(t1, t2);
        assert!((pct - 50.0).abs() < 0.01, "expected 50%, got {pct}");
    }

    #[test]
    fn parses_meminfo_and_nvidia_smi_csv() {
        let mem = "MemTotal:       16384000 kB\nMemFree:         2000000 kB\nMemAvailable:    8192000 kB\n";
        let (used, total) = parse_meminfo_bytes(mem).unwrap();
        assert_eq!(total, 16_384_000 * 1024);
        assert_eq!(used, 8_192_000 * 1024);

        let gpu = parse_nvidia_smi_csv("68, 4096, 16384, 59, 185.5", "RTX 4080").unwrap();
        assert_eq!(gpu.usage_pct, Some(68.0));
        assert_eq!(gpu.vram_used_bytes, Some(4096 * 1024 * 1024));
        assert_eq!(gpu.vram_total_bytes, Some(16384 * 1024 * 1024));
        assert_eq!(gpu.temp_c, Some(59.0));
        assert_eq!(gpu.power_watts, Some(185.5));
    }

    #[test]
    fn live_telemetry_reader_samples_system_cleanly() {
        let mut reader = TelemetryReader::new(None, false);
        let mut stats = SystemStats::default();
        std::thread::sleep(std::time::Duration::from_millis(25));
        reader.sample_into(&mut stats);
        assert!(stats.cpu_pct >= 0.0 && stats.cpu_pct <= 100.0);
        assert!(stats.ram_total_bytes > 0);
        assert_eq!(stats.cpu_history.len(), 1);
    }
}
