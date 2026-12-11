//! Report a cancelled review attempt outside its verdict jobs. Only the
//! scheduler's concurrency annotation identifies supersession; timing and
//! generic shutdown annotations do not.

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{REPO, verdict::positive};

// One page per request. Do not let a large annotation history keep the
// observer running; missing evidence leaves the cause unknown.
const PAGE: &str = "?per_page=100";

fn was_superseded(
    repo: &str,
    run: u64,
    attempt: u64,
    get: impl Fn(&str) -> Result<Value>,
) -> Option<bool> {
    let jobs = get(&format!(
        "repos/{repo}/actions/runs/{run}/attempts/{attempt}/jobs{PAGE}"
    ))
    .ok()?;
    let mut agents = jobs["jobs"]
        .as_array()?
        .iter()
        .filter(|job| job["name"] == "agent / agent" && job["conclusion"] == "cancelled");
    let agent = positive(&agents.next()?["id"])?;
    if agents.next().is_some() {
        return None;
    }

    let annotations = get(&format!(
        "repos/{repo}/check-runs/{agent}/annotations{PAGE}"
    ))
    .ok()?;
    Some(annotations.as_array()?.iter().any(|annotation| {
        annotation["annotation_level"] == "failure"
            && annotation["path"] == ".github"
            && annotation["start_line"] == 1
            && annotation["message"]
                .as_str()
                .and_then(|text| {
                    text.strip_prefix(
                        "Canceling since a higher priority waiting request for review-pull-",
                    )
                })
                .and_then(|text| text.strip_suffix(" exists"))
                .is_some_and(|pr| positive(&Value::String(pr.to_owned())).is_some())
    }))
}

pub(super) fn summary(
    env: &dyn Fn(&str) -> String,
    get: impl Fn(&str) -> Result<Value>,
) -> Result<String> {
    let repo = env("GITHUB_REPOSITORY");
    ensure!(REPO.is_match(&repo), "GITHUB_REPOSITORY must be OWNER/NAME");
    let run =
        positive(&Value::String(env("REVIEW_RUN"))).context("missing or invalid review run ID")?;
    let attempt = positive(&Value::String(env("REVIEW_ATTEMPT")))
        .context("missing or invalid review attempt number")?;
    let server = env("GITHUB_SERVER_URL");
    let server = server.trim_end_matches('/');
    let cause = if was_superseded(&repo, run, attempt, get) == Some(true) {
        "Superseded (GitHub Actions reported a higher-priority request in the PR review concurrency group)."
    } else {
        "Unknown (no matching GitHub Actions concurrency annotation was available)."
    };
    Ok(format!(
        "## Review infrastructure stop\n\n[Review attempt {attempt}]({server}/{repo}/actions/runs/{run}/attempts/{attempt}) was cancelled.\n\nCause: {cause}\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use serde_json::json;

    #[test]
    fn reports_the_cancelled_attempt_without_a_verdict() {
        let agent = json!({"name":"agent / agent", "id":17, "conclusion":"cancelled"});
        let mut scheduler = json!({
            "annotation_level":"failure", "path":".github", "start_line":1,
            "message":"Canceling since a higher priority waiting request for review-pull-42 exists"
        });
        let known = scheduler.clone();
        scheduler["start_line"] = json!(265);
        for (jobs, annotations, expected) in [
            (json!([agent]), Some(json!([known])), "Superseded"),
            (json!([agent]), Some(json!([scheduler])), "Unknown"),
            (
                json!([agent]),
                Some(json!([{"message":"The operation was canceled."}])),
                "Unknown",
            ),
            (json!([agent]), None, "Unknown"),
            (json!([]), None, "Unknown"),
        ] {
            let text = summary(
                &|name| {
                    match name {
                        "GITHUB_REPOSITORY" => "example-org/example",
                        "GITHUB_SERVER_URL" => "https://github.com",
                        "REVIEW_RUN" => "42",
                        "REVIEW_ATTEMPT" => "2",
                        _ => panic!("unexpected variable {name}"),
                    }
                    .into()
                },
                |path| match path {
                    "repos/example-org/example/actions/runs/42/attempts/2/jobs?per_page=100" => {
                        Ok(json!({"jobs": jobs}))
                    }
                    "repos/example-org/example/check-runs/17/annotations?per_page=100" => {
                        assert_ne!(jobs, json!([]));
                        annotations
                            .clone()
                            .ok_or_else(|| anyhow!("annotations unavailable"))
                    }
                    _ => panic!("unexpected API path {path}"),
                },
            )
            .unwrap();
            assert!(text.starts_with("## Review infrastructure stop\n"));
            assert!(text.contains(
                "https://github.com/example-org/example/actions/runs/42/attempts/2) was cancelled."
            ));
            assert!(text.contains(&format!("\nCause: {expected} (")), "{text}");
            assert!(!text.contains("VERDICT:"));
        }
    }
}
