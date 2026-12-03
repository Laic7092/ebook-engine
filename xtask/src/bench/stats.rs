//! 样本统计：分位数比单个中位数更能说明“真机上会不会卡”。

#[derive(Clone, Copy, Debug, Default)]
pub struct Summary {
    pub p50: u64,
    pub p90: u64,
    pub max: u64,
    /// 变异系数（标准差 / 均值）。> 0.15 说明这一项测不稳，先别拿来 gate。
    pub cv: f64,
    /// 这次采样前后的参考负载耗时（ns，取两次的较小者）。
    ///
    /// 0 表示这个 Summary 不是 `measure` 产出的（例如逐帧样本），
    /// 归一化时回退到整轮的 calib。
    pub calib: u64,
}

pub fn summarize(samples: &[u64]) -> Summary {
    if samples.is_empty() {
        return Summary::default();
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let mean = sorted.iter().map(|v| *v as f64).sum::<f64>() / n as f64;
    let var = sorted
        .iter()
        .map(|v| {
            let d = *v as f64 - mean;
            d * d
        })
        .sum::<f64>()
        / n as f64;
    Summary {
        p50: sorted[n / 2],
        p90: sorted[(n * 9 / 10).min(n - 1)],
        max: sorted[n - 1],
        cv: if mean > 0.0 { var.sqrt() / mean } else { 0.0 },
        calib: 0,
    }
}
