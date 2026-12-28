//! The job `release.yml` waits for exists in `coder.yml`.
//!
//! `release.yml`'s gate polls the jobs API for a `coder.yml` job by its `name:` (the API offers nothing
//! stabler) and passes only when that job succeeded on the tag's commit. When `coder.yml` split its
//! image job in two and renamed it, the name `release.yml` waited for stopped existing, so no release
//! could pass the gate. The name is a contract: this check reads it from `release.yml`'s `JOB:` and
//! fails when `coder.yml` has no job with exactly that `name:`.
//!
//! The builds of `release.yml` run beside the gate. So the check also fails when a job that can sign
//! (`id-token: write`) or write to the GitHub release (`contents: write`) does not need `gate` directly.

use anyhow::{Result, bail};

use crate::util::read;

/// The job named by `JOB:` in the release workflow, or why there is not exactly one.
pub fn job_of(release: &str) -> Result<String, String> {
    let jobs: Vec<&str> = release
        .lines()
        .filter_map(|l| {
            let t = l.trim_start();
            t.strip_prefix("JOB:").map(str::trim_start)
        })
        .collect();
    match jobs.as_slice() {
        [] => Err("release.yml has no JOB: line naming the coder.yml job it waits for".into()),
        [""] => Err("release.yml has no JOB: line naming the coder.yml job it waits for".into()),
        [one] => Ok((*one).to_string()),
        _ => Err("release.yml has more than one JOB: line; the gate waits for one job".into()),
    }
}

/// A job's `name:` is indented four spaces, directly under its id; a step's is deeper.
pub fn has_job(coder: &str, job: &str) -> bool {
    let want = format!("    name: {job}");
    coder.lines().any(|l| l == want)
}

/// The jobs of the release workflow that can sign or write a release and do not need `gate`.
pub fn ungated(release: &str) -> Vec<String> {
    let mut jobs: Vec<(String, bool, bool)> = Vec::new();
    for line in release.lines().skip_while(|l| *l != "jobs:").skip(1) {
        let name = line
            .strip_prefix("  ")
            .and_then(|l| l.strip_suffix(':'))
            .filter(|l| !l.starts_with([' ', '#']));
        if let Some(name) = name {
            jobs.push((name.to_string(), false, false));
        } else if let Some((_, publishes, gated)) = jobs.last_mut() {
            *publishes |= ["      id-token: write", "      contents: write"].contains(&line);
            if let Some(needs) = line.strip_prefix("    needs:") {
                *gated = needs
                    .split([' ', ',', '[', ']'])
                    .any(|needed| needed == "gate");
            }
        }
    }
    jobs.into_iter()
        .filter(|(_, publishes, gated)| *publishes && !gated)
        .map(|(name, ..)| name)
        .collect()
}

pub fn run() -> Result<()> {
    let release = read(".github/workflows/release.yml")?;
    let ungated = ungated(&release);
    if !ungated.is_empty() {
        bail!(
            "release.yml: {} can sign or publish and does not need `gate`",
            ungated.join(", ")
        );
    }
    let job = match job_of(&release) {
        Ok(j) => j,
        Err(m) => bail!("{m}"),
    };
    if !has_job(&read(".github/workflows/coder.yml")?, &job) {
        eprintln!(
            "release.yml waits for the coder.yml job named '{job}', and coder.yml has no job with that name."
        );
        eprintln!("Rename one to match the other: the name is a contract between the two files.");
        bail!("gate-job: no such job");
    }
    println!("coder.yml has the job '{job}' that release.yml waits for");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_is_read_from_the_one_job_line() {
        assert_eq!(
            job_of("env:\n  JOB: push the image\n").unwrap(),
            "push the image"
        );
    }

    #[test]
    fn no_job_line_and_two_job_lines_fail() {
        assert!(
            job_of("env:\n  X: 1\n")
                .unwrap_err()
                .contains("no JOB: line")
        );
        assert!(
            job_of("  JOB: a\n  JOB: b\n")
                .unwrap_err()
                .contains("more than one")
        );
    }

    #[test]
    fn a_job_that_signs_or_publishes_needs_the_gate() {
        let job = |needs: &str, permission: &str| {
            format!(
                "on: x\njobs:\n  gate:\n    needs: tag\n  publish:\n    needs: {needs}\n    permissions:\n      {permission}\n    steps: []\n"
            )
        };
        for permission in ["id-token: write", "contents: write"] {
            assert!(ungated(&job("[gate, build]", permission)).is_empty());
            assert!(ungated(&job("gate", permission)).is_empty());
            assert_eq!(ungated(&job("[tag, build]", permission)), ["publish"]);
        }
        assert!(ungated(&job("tag", "contents: read")).is_empty());
    }

    #[test]
    fn only_a_job_level_name_counts() {
        let coder = "jobs:\n  a:\n    name: push the image\n    steps:\n      - name: other\n        name: x\n";
        assert!(has_job(coder, "push the image"));
        assert!(!has_job(coder, "other"));
        assert!(!has_job(coder, "push the"));
    }
}
