//! `xtask bench`：三层基准 + 归一化 + 内存/能耗画像。
//!
//! 输出分两路：
//! - **stdout**：`#` 元信息 + 每行 `name<TAB>ns<TAB>norm<TAB>norm_per_unit<TAB>
//!   units<TAB>unit<TAB>share<TAB>bytes<TAB>counters`，给 `scripts/bench.sh`
//!   聚合并和预算比对；
//! - **stderr**：给人看的分位表（p50/p90/CV/share）。
//!
//! 为什么有 `norm`：绝对 ns 跟频率、电池、散热强相关。同进程先跑一个固定
//! 参考负载得到 `calib_ns`，`norm = ns * 1e6 / calib_ns`，把“机器今天多快”
//! 约掉，跨机器/跨电源状态才有可比性。预算只写在 `norm` 与 `bytes` 上。

use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

pub mod alloc;
mod cases;
mod host;
mod stats;

pub use alloc::Counting as Allocator;

#[derive(Clone, Copy)]
pub struct Cfg {
    pub iters: usize,
    pub warmup: usize,
    pub reps: u64,
}

/// 像 [`measure`]，但每次采样（含预热）前先跑一次 `setup`，且不计入耗时。
/// 用来测“冷缓存”成本：清缓存本身不该算进被测操作。
pub fn measure_with_setup(
    cfg: Cfg,
    mut setup: impl FnMut(),
    mut run: impl FnMut(),
) -> stats::Summary {
    let iters = override_iters().unwrap_or(cfg.iters).max(1);
    let before = calibrate();
    for _ in 0..cfg.warmup {
        setup();
        for _ in 0..cfg.reps {
            run();
        }
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        setup();
        let start = Instant::now();
        for _ in 0..cfg.reps {
            run();
        }
        samples.push((start.elapsed().as_nanos() as u64) / cfg.reps.max(1));
    }
    let after = calibrate();
    let mut summary = stats::summarize(&samples);
    summary.calib = before.min(after);
    summary
}

pub fn measure(cfg: Cfg, mut run: impl FnMut()) -> stats::Summary {
    let iters = override_iters().unwrap_or(cfg.iters).max(1);
    // 采样本前后各量一次参考负载：机器中途降频/被抢 CPU 时，用这两次的
    // 较小值归一化，比整轮一个常数稳。
    let before = calibrate();
    for _ in 0..cfg.warmup {
        for _ in 0..cfg.reps {
            run();
        }
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let start = Instant::now();
        for _ in 0..cfg.reps {
            run();
        }
        samples.push((start.elapsed().as_nanos() as u64) / cfg.reps.max(1));
    }
    let after = calibrate();
    let mut summary = stats::summarize(&samples);
    summary.calib = before.min(after);
    summary
}

/// 跑一次固定负载，同时读走 `ebook-ir` 的阶段计时。
///
/// 返回（各阶段 Summary[], 总耗时 Summary）。阶段是**含嵌套**的原始累加：
/// `flow` 包含 `shape`，调用方在展示时自行做减法。
pub fn measure_phases(
    cfg: Cfg,
    mut run: impl FnMut(),
) -> (
    [stats::Summary; ebook_ir::perf::Phase::COUNT],
    stats::Summary,
) {
    use ebook_ir::perf::Phase;
    ebook_ir::perf::enable();
    let before = calibrate();
    let iters = override_iters().unwrap_or(cfg.iters).max(1);
    for _ in 0..cfg.warmup {
        for _ in 0..cfg.reps {
            run();
        }
    }
    let mut per: [Vec<u64>; Phase::COUNT] = std::array::from_fn(|_| Vec::with_capacity(iters));
    let mut totals = Vec::with_capacity(iters);
    for _ in 0..iters {
        ebook_ir::perf::reset();
        let start = Instant::now();
        for _ in 0..cfg.reps {
            run();
        }
        let total = (start.elapsed().as_nanos() as u64) / cfg.reps.max(1);
        let phases = ebook_ir::perf::take();
        for (index, slot) in per.iter_mut().enumerate() {
            slot.push(phases[index] / cfg.reps.max(1));
        }
        totals.push(total);
    }
    let after = calibrate();
    ebook_ir::perf::disable();
    let calib = before.min(after);
    let mut phases: [stats::Summary; Phase::COUNT] =
        std::array::from_fn(|index| stats::summarize(&per[index]));
    let mut total = stats::summarize(&totals);
    for summary in phases.iter_mut() {
        summary.calib = calib;
    }
    total.calib = calib;
    (phases, total)
}

/// 在计数分配器下跑一次，返回分配次数/累计字节/峰值。
pub fn alloc_stats(mut run: impl FnMut()) -> alloc::AllocStats {
    let scope = alloc::Scope::start();
    run();
    scope.stop()
}

/// 只取峰值，给不关心次数的场景用。
pub fn peak_bytes(run: impl FnMut()) -> u64 {
    alloc_stats(run).peak
}

fn override_iters() -> Option<usize> {
    std::env::var("BENCH_ITERS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
}

/// 固定参考负载：4 MiB memcpy + 1M 次依赖链 xorshift。
///
/// 前者惩罚内存带宽/缓存状态，后者惩罚频率与分支预测；两者合起来对电源
/// 策略和降频很敏感，正好用来做归一化基准。
fn calibrate() -> u64 {
    let src = vec![0xA5u8; 4 << 20];
    let mut dst = vec![0u8; 4 << 20];
    // 先摸一遍页，避免第一次把缺页算进基准。
    dst.copy_from_slice(&src);
    let mut samples = Vec::with_capacity(9);
    for _ in 0..9 {
        let start = Instant::now();
        dst.copy_from_slice(&src);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..(1 << 20) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
        }
        black_box((x, &dst[0]));
        samples.push(start.elapsed().as_nanos() as u64);
    }
    // 用中位数而不是最小值：采样本身取的是中位数，分母也要用同样的口径。
    // 用最小值会在“被抢 CPU”时把分母压得过低，norm 整体虚高。
    samples.sort_unstable();
    samples.get(samples.len() / 2).copied().unwrap_or(1).max(1)
}

pub fn run(args: Vec<String>) -> ExitCode {
    match run_inner(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("bench: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run_inner(args: &[String]) -> Result<(), String> {
    let mut filter: Option<String> = None;
    let mut list = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--list" => list = true,
            "--filter" => {
                index += 1;
                filter = args.get(index).cloned();
            }
            "-h" | "--help" => {
                eprintln!(
                    "usage: xtask bench [--list] [--filter SUBSTR]\n\n\
                     输出 TSV 到 stdout、分位表到 stderr。预算与本地基线的比对在\n\
                     scripts/bench.sh 里做。BENCH_ITERS 可覆盖每个用例的采样数。"
                );
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        index += 1;
    }

    let host = host::HostInfo::detect();
    let mut energy = host::EnergyMeter::detect();
    if let Some(meter) = energy.as_mut() {
        meter.start();
    }

    let calib = calibrate();
    let outcomes = cases::collect()?;
    let elapsed_energy = energy.as_mut().and_then(|meter| meter.stop_joules());

    println!(
        "# bench: os={} arch={} cores={} load1={:.2} power={} rss_peak={} calib_ns={} rustc={} profile={}"
        ,
        host.os,
        host.arch,
        host.cores,
        host.load1,
        host.power,
        host.rss_peak,
        calib,
        std::env::var("BENCH_RUSTC").unwrap_or_else(|_| String::from("unknown")),
        std::env::var("BENCH_PROFILE").unwrap_or_else(|_| String::from("unknown")),
    );
    println!("# cpu: {}", host.cpu);
    match elapsed_energy {
        Some(joules) => println!("# energy_j: {joules:.3}"),
        None => println!("# energy_j: n/a"),
    }
    let warnings = host.untrusted();
    if !warnings.is_empty() {
        println!("# warning: {}", warnings.join("; "));
    }

    let selected: Vec<&cases::Outcome> = outcomes
        .iter()
        .filter(|case| match &filter {
            Some(needle) => case.name.contains(needle.as_str()),
            None => true,
        })
        .collect();

    if list {
        for case in &selected {
            eprintln!("{}\t{}", case.name, case.unit);
        }
        return Ok(());
    }
    if selected.is_empty() {
        return Err(String::from("no benchmark matched the filter"));
    }

    let mut totals = std::collections::BTreeMap::new();
    for case in &selected {
        if case.total {
            totals.insert(case.group.as_str(), case.summary.p50 as f64);
        }
    }

    println!("# name\tns\tnorm\tnorm_per_unit\tunits\tunit\tshare\tbytes\tcounters");
    for case in &selected {
        let ns = case.summary.p50;
        let case_calib = if case.summary.calib > 0 {
            case.summary.calib
        } else {
            calib
        };
        let norm = ns as f64 * 1_000_000.0 / case_calib as f64;
        let per_unit = if case.units > 0.0 {
            norm / case.units
        } else {
            0.0
        };
        let share = totals
            .get(case.group.as_str())
            .filter(|total| **total > 0.0)
            .map(|total| ns as f64 * 100.0 / total);
        let bytes = case.bytes.filter(|bytes| *bytes > 0);
        let counters = case
            .counters
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join(";");
        println!(
            "{}\t{}\t{:.3}\t{:.4}\t{:.3}\t{}\t{}\t{}\t{}",
            case.name,
            ns,
            norm,
            per_unit,
            case.units,
            case.unit,
            share.map(|value| format!("{value:.1}")).unwrap_or_default(),
            bytes.map(|value| value.to_string()).unwrap_or_default(),
            counters,
        );
    }

    print_table(&selected, calib, &totals);
    Ok(())
}

fn print_table(
    selected: &[&cases::Outcome],
    calib: u64,
    totals: &std::collections::BTreeMap<&str, f64>,
) {
    let width = selected
        .iter()
        .map(|case| case.name.len())
        .max()
        .unwrap_or(8)
        .max(20);
    eprintln!(
        "{:width$}  {:>10}  {:>10}  {:>10}  {:>6}  {:>7}  {:>12}  {:>10}",
        "case", "p50", "p90", "max", "cv", "share", "per unit", "bytes"
    );
    for case in selected {
        let share = totals
            .get(case.group.as_str())
            .filter(|total| **total > 0.0)
            .map(|total| format!("{:.1}%", case.summary.p50 as f64 * 100.0 / total))
            .unwrap_or_default();
        let per_unit = if case.units > 0.0 {
            format!(
                "{:.1} ns/{}",
                case.summary.p50 as f64 / case.units,
                case.unit
            )
        } else {
            String::new()
        };
        eprintln!(
            "{:width$}  {:>10}  {:>10}  {:>10}  {:>6.3}  {:>7}  {:>12}  {:>10}",
            case.name,
            human(case.summary.p50),
            human(case.summary.p90),
            human(case.summary.max),
            case.summary.cv,
            share,
            per_unit,
            case.bytes.map(human_bytes).unwrap_or_default(),
        );
    }
    eprintln!(
        "# calib={} ns; norm = ns / calib (portable across frequency/power states)",
        calib
    );
}

fn human(ns: u64) -> String {
    if ns >= 1_000_000_000 {
        format!("{:.2} s", ns as f64 / 1e9)
    } else if ns >= 1_000_000 {
        format!("{:.2} ms", ns as f64 / 1e6)
    } else if ns >= 1_000 {
        format!("{:.2} µs", ns as f64 / 1e3)
    } else {
        format!("{ns} ns")
    }
}

fn human_bytes(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MiB", bytes as f64 / (1 << 20) as f64)
    } else if bytes >= 1 << 10 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}
