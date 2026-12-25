use anyhow::{anyhow, Result};
use harbor_core::VerifierResult;
use harbor_runtime::SandboxEnvironment;
use std::collections::BTreeMap;
use std::path::Path;

/// Run `tests/test.sh` inside the sandbox and parse `/logs/verifier/reward.{txt,json}`.
pub async fn run_verifier(
    env: &dyn SandboxEnvironment,
    task_dir: &Path,
    verifier_out_dir: &Path,
    timeout_sec: Option<f64>,
) -> Result<VerifierResult> {
    let tests_dir = task_dir.join("tests");
    let test_sh = tests_dir.join("test.sh");
    if !tokio::fs::try_exists(&test_sh).await.unwrap_or(false) {
        return Err(anyhow!("verifier script not found: {}", test_sh.display()));
    }
    tokio::fs::create_dir_all(verifier_out_dir).await?;

    env.upload_dir(&tests_dir, "/tests").await?;
    let _ = env
        .exec(
            "mkdir -p /logs/verifier && chmod +x /tests/test.sh && /tests/test.sh",
            None,
            None,
            timeout_sec,
        )
        .await?;

    env.download_dir("/logs/verifier", verifier_out_dir).await?;
    let out_dir = verifier_out_dir.to_path_buf();
    tokio::task::spawn_blocking(move || parse_verifier_rewards(&out_dir)).await?
}

/// Parse reward.txt or reward.json (also checking nested `verifier/` from Docker archive extraction).
pub fn parse_verifier_rewards(dir: &Path) -> Result<VerifierResult> {
    let candidates = [dir.to_path_buf(), dir.join("verifier")];
    for base in &candidates {
        let json_path = base.join("reward.json");
        if json_path.exists() {
            let text = std::fs::read_to_string(&json_path)?;
            let map: BTreeMap<String, f64> = serde_json::from_str(&text)?;
            return Ok(VerifierResult { rewards: Some(map) });
        }
        let txt_path = base.join("reward.txt");
        if txt_path.exists() {
            let text = std::fs::read_to_string(&txt_path)?;
            let val: f64 = text
                .trim()
                .parse()
                .map_err(|e| anyhow!("invalid reward.txt value '{text}': {e}"))?;
            let mut map = BTreeMap::new();
            map.insert("reward".to_string(), val);
            return Ok(VerifierResult { rewards: Some(map) });
        }
    }
    Err(anyhow!(
        "No reward file found at {}/reward.txt or {}/reward.json",
        dir.display(),
        dir.display()
    ))
}

/// RewardKit v0.31+ aggregations: pass-style aggregations strictly require score >= 1.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aggregation {
    AllPass,
    AnyPass,
    RequiredPass,
    WeightedMean,
    Threshold,
}

pub fn aggregate_scores(
    mode: Aggregation,
    scores: &[f64],
    weights: Option<&[f64]>,
    threshold: f64,
) -> f64 {
    if scores.is_empty() {
        return 0.0;
    }
    match mode {
        Aggregation::AllPass | Aggregation::RequiredPass => {
            if scores.iter().all(|&s| s >= 1.0) {
                1.0
            } else {
                0.0
            }
        }
        Aggregation::AnyPass => {
            if scores.iter().any(|&s| s >= 1.0) {
                1.0
            } else {
                0.0
            }
        }
        Aggregation::WeightedMean => {
            if let Some(ws) = weights {
                let wsum: f64 = ws.iter().sum();
                if wsum == 0.0 {
                    return 0.0;
                }
                scores
                    .iter()
                    .zip(ws.iter())
                    .map(|(s, w)| s * w)
                    .sum::<f64>()
                    / wsum
            } else {
                scores.iter().sum::<f64>() / scores.len() as f64
            }
        }
        Aggregation::Threshold => {
            let m = scores.iter().sum::<f64>() / scores.len() as f64;
            if m >= threshold {
                1.0
            } else {
                0.0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rewardkit_pass_requires_full_marks() {
        assert_eq!(
            aggregate_scores(Aggregation::AllPass, &[1.0, 0.99], None, 0.0),
            0.0
        );
        assert_eq!(
            aggregate_scores(Aggregation::AllPass, &[1.0, 1.0], None, 0.0),
            1.0
        );
        assert_eq!(
            aggregate_scores(Aggregation::AnyPass, &[0.5, 0.9], None, 0.0),
            0.0
        );
        assert_eq!(
            aggregate_scores(Aggregation::AnyPass, &[0.5, 1.0], None, 0.0),
            1.0
        );
        assert_eq!(
            aggregate_scores(Aggregation::Threshold, &[0.5, 1.0], None, 0.75),
            1.0
        );
    }
}
