use crate::models::TrialResult;
use std::collections::{BTreeMap, BTreeSet};

/// Exact unbiased pass@k estimator matching upstream `harbor/utils/pass_at_k.py`.
pub fn pass_at_k_for_task(n: usize, c: usize, k: usize) -> f64 {
    if n < c || n - c < k {
        return 1.0;
    }
    let mut product = 1.0_f64;
    for i in 0..k {
        product *= (n - c - i) as f64 / (n - i) as f64;
    }
    1.0 - product
}

/// Compute pass@k for all sorted `ks` in a single O(max(ks)) incremental pass (eliminates O(m^2)).
pub fn pass_at_k_series(n: usize, c: usize, ks: &[usize]) -> Vec<(usize, f64)> {
    let mut out = Vec::with_capacity(ks.len());
    let mut product = 1.0_f64;
    let mut idx = 0usize;
    for &k in ks {
        if n < c || n - c < k {
            out.push((k, 1.0));
            continue;
        }
        while idx < k {
            product *= (n - c - idx) as f64 / (n - idx) as f64;
            idx += 1;
        }
        out.push((k, 1.0 - product));
    }
    out
}

/// Exact eligible k schedule matching upstream: powers of 2 (2, 4, 8...) + multiples of 5 (5, 10, 15...).
pub fn eligible_k_values(max_k: usize) -> Vec<usize> {
    let mut set = BTreeSet::new();
    let mut k = 2;
    while k <= max_k {
        set.insert(k);
        k *= 2;
    }
    let mut k = 5;
    while k <= max_k {
        set.insert(k);
        k += 5;
    }
    set.into_iter().collect()
}

pub fn compute_pass_at_k_by_evals(
    trials: &[TrialResult],
) -> BTreeMap<String, BTreeMap<usize, f64>> {
    let mut groups: BTreeMap<String, Vec<&TrialResult>> = BTreeMap::new();
    for t in trials {
        groups.entry(t.evals_key()).or_default().push(t);
    }

    let mut out = BTreeMap::new();
    for (eval_key, group) in groups {
        let mut task_successes: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut aborted = false;
        for t in group {
            if !t.reward_valid {
                continue;
            }
            let Some(ref vr) = t.verifier_result else {
                continue;
            };
            let Some(ref rewards) = vr.rewards else {
                continue;
            };
            if rewards.len() != 1 {
                aborted = true;
                break;
            }
            let val = *rewards.values().next().unwrap();
            if val != 0.0 && val != 1.0 {
                aborted = true;
                break;
            }
            task_successes
                .entry(t.task_name.as_str())
                .or_default()
                .push(val as usize);
        }
        if aborted || task_successes.is_empty() {
            continue;
        }
        let min_trials = task_successes.values().map(|v| v.len()).min().unwrap_or(0);
        let ks = eligible_k_values(min_trials);
        if ks.is_empty() {
            continue;
        }
        let n_tasks = task_successes.len() as f64;
        let mut map: BTreeMap<usize, f64> = ks.iter().map(|&k| (k, 0.0)).collect();
        for succ in task_successes.values() {
            let c: usize = succ.iter().sum();
            for (k, v) in pass_at_k_series(succ.len(), c, &ks) {
                *map.get_mut(&k).unwrap() += v;
            }
        }
        for v in map.values_mut() {
            *v /= n_tasks;
        }
        out.insert(eval_key, map);
    }
    out
}

pub fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    Some(values.iter().sum::<f64>() / values.len() as f64)
}

pub fn min_val(values: &[f64]) -> Option<f64> {
    values.iter().copied().reduce(f64::min)
}

pub fn max_val(values: &[f64]) -> Option<f64> {
    values.iter().copied().reduce(f64::max)
}

pub fn sum_val(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    Some(values.iter().sum())
}
