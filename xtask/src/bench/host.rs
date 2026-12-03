//! 运行环境：用来判断这次数字能不能信，以及跨机器对比时缺了什么上下文。
//!
//! 全部走 `/proc` 与 `/sys`，非 Linux 上退化成 `unknown`，不引依赖。

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct HostInfo {
    pub os: &'static str,
    pub arch: &'static str,
    pub cpu: String,
    pub cores: usize,
    pub load1: f64,
    /// `AC` / `Discharging` / `Charging` / `unknown`
    pub power: String,
    pub rss_peak: u64,
}

impl HostInfo {
    pub fn detect() -> Self {
        Self {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            cpu: cpu_model(),
            cores: std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
            load1: load1(),
            power: battery_state(),
            rss_peak: peak_rss(),
        }
    }

    /// 这些条件会让绝对时间失去可比性；归一化之后还能用，但要显式标注。
    pub fn untrusted(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.power == "Discharging" {
            out.push(String::from("on battery"));
        }
        if self.load1 > self.cores as f64 * 0.75 {
            out.push(format!("load1 {:.2} on {} cores", self.load1, self.cores));
        }
        // 桌面 Linux 没有电池是正常的；只有明确 "Discharging" 才算不可信。
        out
    }
}

fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

fn cpu_model() -> String {
    let Ok(text) = std::fs::read_to_string("/proc/cpuinfo") else {
        return String::from("unknown");
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("model name") {
            if let Some((_, value)) = rest.split_once(':') {
                return value.trim().to_string();
            }
        }
    }
    String::from("unknown")
}

fn load1() -> f64 {
    read_trim(Path::new("/proc/loadavg"))
        .and_then(|s| s.split_whitespace().next().map(str::to_string))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0)
}

fn battery_state() -> String {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return String::from("unknown");
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let kind = read_trim(&dir.join("type")).unwrap_or_default();
        if kind != "Battery" {
            continue;
        }
        if let Some(status) = read_trim(&dir.join("status")) {
            return status;
        }
    }
    String::from("unknown")
}

fn peak_rss() -> u64 {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb: u64 = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            return kb * 1024;
        }
    }
    0
}

/// 可选的能耗表。Linux RAPL 有就读，没有（WSL/AMD 常见）就返回 `None`。
///
/// 只取顶层 domain（`intel-rapl:0`、`intel-rapl-mmio:0`），不再下钻 zone，
/// 否则 package 与 core 会被重复累加。
pub struct EnergyMeter {
    files: Vec<PathBuf>,
    start: u64,
}

impl EnergyMeter {
    pub fn detect() -> Option<Self> {
        let entries = std::fs::read_dir("/sys/class/powercap").ok()?;
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.starts_with("intel-rapl:") || name.starts_with("intel-rapl-mmio:")) {
                continue;
            }
            let path = entry.path().join("energy_uj");
            if path.exists() {
                files.push(path);
            }
        }
        if files.is_empty() {
            return None;
        }
        Some(Self { files, start: 0 })
    }

    fn total(&self) -> u64 {
        self.files
            .iter()
            .filter_map(|path| read_trim(path))
            .filter_map(|s| s.parse::<u64>().ok())
            .fold(0u64, u64::saturating_add)
    }

    pub fn start(&mut self) {
        self.start = self.total();
    }

    pub fn stop_joules(&mut self) -> Option<f64> {
        let end = self.total();
        if end < self.start {
            // 计数器回绕或表被重置：本次不给数，别编。
            return None;
        }
        Some((end - self.start) as f64 / 1_000_000.0)
    }
}
