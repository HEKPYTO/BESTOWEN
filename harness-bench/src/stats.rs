use crate::rng::Mt;
use serde_json::{json, Value};

pub(crate) fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(ordered[ordered.len() / 2])
}

pub(crate) fn percentile(values: &[f64], fraction: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let index = ((fraction * ordered.len() as f64) as usize).min(ordered.len() - 1);
    Some(ordered[index])
}

pub(crate) fn bootstrap_ci(
    values: &[f64],
    confidence: f64,
    draws: usize,
    seed: u64,
) -> Option<(f64, f64)> {
    if values.is_empty() {
        return None;
    }
    if values.len() == 1 {
        return Some((values[0], values[0]));
    }
    let mut rng = Mt::with_python_seed(seed);
    let mut estimates = Vec::with_capacity(draws);
    for _ in 0..draws {
        let sample: Vec<f64> = (0..values.len())
            .map(|_| values[rng.randbelow(values.len())])
            .collect();
        if let Some(value) = median(&sample) {
            estimates.push(value);
        }
    }
    let alpha = (1.0 - confidence) / 2.0;
    let lower = percentile(&estimates, alpha)?;
    let upper = percentile(&estimates, 1.0 - alpha)?;
    Some((lower, upper))
}

pub(crate) fn ci_value(values: &[f64], confidence: f64, draws: usize) -> Value {
    match bootstrap_ci(values, confidence, draws, 1729) {
        None => Value::Null,
        Some((lower, upper)) => json!({
            "confidence": confidence,
            "bootstrap": draws,
            "lower_ms": lower,
            "upper_ms": upper,
        }),
    }
}

pub(crate) fn stat_string(values: &[f64], digits: usize) -> String {
    if values.is_empty() {
        return "n/a".to_string();
    }
    let med = median(values).unwrap_or(0.0);
    let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    format!(
        "{med:.prec$} ms (min {min:.prec$} max {max:.prec$}, n={})",
        values.len(),
        prec = digits,
    )
}
