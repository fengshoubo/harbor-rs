use harbor_agents::list_agents;
use harbor_core::metrics::{eligible_k_values, pass_at_k_for_task};
use harbor_core::security::{compute_dir_digest, extract_tar_data_filtered, redact_secrets};
use harbor_core::TrialResult;
use harbor_lint::lint_path;
use harbor_orchestrator::run_orchestrator_scale_bench;
use harbor_runtime::list_environments;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use std::path::Path;

#[pyfunction]
fn version() -> &'static str {
    harbor_core::HARBOR_VERSION
}

#[pyfunction]
fn rust_list_agents() -> Vec<String> {
    list_agents()
}

#[pyfunction]
fn rust_list_environments() -> Vec<String> {
    list_environments()
}

#[pyfunction]
fn rust_lint_path_json(path: &str) -> PyResult<String> {
    let findings = lint_path(Path::new(path));
    serde_json::to_string(&findings).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn rust_pass_at_k(n: usize, c: usize, k: usize) -> f64 {
    pass_at_k_for_task(n, c, k)
}

#[pyfunction]
fn rust_eligible_k_values(max_k: i64) -> Vec<usize> {
    if max_k < 2 {
        return Vec::new();
    }
    eligible_k_values(max_k as usize)
}

#[pyfunction]
fn rust_parse_trial_results_batch(raw_json_list: Vec<String>) -> PyResult<usize> {
    let mut ok = 0usize;
    for raw in raw_json_list {
        let _: TrialResult =
            serde_json::from_str(&raw).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        ok += 1;
    }
    Ok(ok)
}

#[pyfunction]
fn rust_extract_tar_safe(tar_bytes: &[u8], dest: &str) -> PyResult<(usize, usize, Vec<String>)> {
    let rep = extract_tar_data_filtered(tar_bytes, Path::new(dest))
        .map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    Ok((rep.files_extracted, rep.dirs_created, rep.skipped_entries))
}

#[pyfunction]
fn rust_dir_digest(dir: &str) -> PyResult<String> {
    compute_dir_digest(Path::new(dir)).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn rust_redact_secrets(text: &str) -> String {
    redact_secrets(text)
}

#[pyfunction]
fn rust_bench_orchestrator_json(
    n_concurrent: usize,
    total_trials: usize,
    delay_ms: u64,
) -> PyResult<String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let rep = rt.block_on(run_orchestrator_scale_bench(
        n_concurrent,
        total_trials,
        delay_ms,
    ));
    serde_json::to_string(&rep).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pymodule]
fn _harbor_rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add_function(wrap_pyfunction!(rust_list_agents, m)?)?;
    m.add_function(wrap_pyfunction!(rust_list_environments, m)?)?;
    m.add_function(wrap_pyfunction!(rust_lint_path_json, m)?)?;
    m.add_function(wrap_pyfunction!(rust_pass_at_k, m)?)?;
    m.add_function(wrap_pyfunction!(rust_eligible_k_values, m)?)?;
    m.add_function(wrap_pyfunction!(rust_parse_trial_results_batch, m)?)?;
    m.add_function(wrap_pyfunction!(rust_extract_tar_safe, m)?)?;
    m.add_function(wrap_pyfunction!(rust_dir_digest, m)?)?;
    m.add_function(wrap_pyfunction!(rust_redact_secrets, m)?)?;
    m.add_function(wrap_pyfunction!(rust_bench_orchestrator_json, m)?)?;
    Ok(())
}
