//! A commit, followed to the cluster: pushed, built (its CI checks, through `gh`), deployed (an
//! Argo CD app runs it: its git revision, or an image tagged with it), rolled out, then settled
//! (healthy, no restarts, for a while).

use crate::argo::App;
use crate::kube::{age, now};
use crate::repo::{self, Repo};
use crate::workloads::{self, LogOpts, PodInfo, pod_info};
use anyhow::{Context, Result};
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::ListParams;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Done,
    Running,
    Waiting,
    Failed,
    /// What it runs can't be told from the cluster (images tagged `1.4.2`, another branch).
    Unknown,
    Skipped,
}

impl State {
    pub fn finished(self) -> bool {
        matches!(self, State::Done | State::Failed | State::Unknown)
    }

    pub fn mark(self) -> &'static str {
        match self {
            State::Done => "✓",
            State::Running => "~",
            State::Waiting => "·",
            State::Failed => "✗",
            State::Unknown => "?",
            State::Skipped => "-",
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Step {
    pub name: &'static str,
    pub state: State,
    pub detail: String,
}

fn step(name: &'static str, state: State, detail: impl Into<String>) -> Step {
    Step {
        name,
        state,
        detail: detail.into(),
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Commit {
    pub sha: String,
    pub short: String,
    pub subject: String,
    pub pushed: bool,
    #[serde(skip)]
    dir: PathBuf,
    /// `acme/api`, when it's on GitHub.
    #[serde(skip)]
    github: Option<String>,
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

pub fn commit(dir: &Path, rev: &str, repo: &Repo) -> Result<Commit> {
    let root = herdr_kit::scope::project_root(dir);
    let sha = git(
        &root,
        &["rev-parse", "--verify", &format!("{rev}^{{commit}}")],
    )
    .with_context(|| format!("{rev} isn't a commit in {}", root.display()))?;
    let subject = git(&root, &["log", "-1", "--format=%s", &sha]).unwrap_or_default();
    let pushed = git(&root, &["branch", "-r", "--contains", &sha]).is_some_and(|b| !b.is_empty());
    Ok(Commit {
        short: sha[..7].to_string(),
        github: repo
            .remote
            .as_deref()
            .and_then(|r| r.strip_prefix("github.com/"))
            .map(String::from),
        sha,
        subject,
        pushed,
        dir: root,
    })
}

enum Rel {
    /// It is the commit, or comes after it.
    Has,
    /// It comes before: the commit isn't there yet, `n` commits behind.
    Behind(usize),
    Other,
}

impl Commit {
    fn resolve(&self, rev: &str) -> Option<String> {
        let verify = |r: &str| {
            git(
                &self.dir,
                &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")],
            )
        };
        verify(rev).or_else(|| {
            git(&self.dir, &["fetch", "-q", "origin", rev])?;
            verify(rev)
        })
    }

    /// How a revision something runs relates to this commit.
    fn relation(&self, rev: &str) -> Rel {
        if rev.len() >= 7 && self.sha.starts_with(rev) {
            return Rel::Has;
        }
        let Some(rev) = self.resolve(rev) else {
            return Rel::Other;
        };
        let ancestor = |a: &str, b: &str| {
            Command::new("git")
                .arg("-C")
                .arg(&self.dir)
                .args(["merge-base", "--is-ancestor", a, b])
                .status()
                .is_ok_and(|s| s.success())
        };
        if ancestor(&self.sha, &rev) {
            Rel::Has
        } else if ancestor(&rev, &self.sha) {
            Rel::Behind(
                git(
                    &self.dir,
                    &["rev-list", "--count", &format!("{rev}..{}", self.sha)],
                )
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            )
        } else {
            Rel::Other
        }
    }
}

/// The commit's CI: its check runs on GitHub, through `gh`.
pub fn ci(c: &Commit) -> Step {
    let name = "built";
    let Some(gh_repo) = &c.github else {
        return step(name, State::Skipped, "not on GitHub");
    };
    let out = Command::new("gh")
        .args([
            "api",
            &format!("repos/{gh_repo}/commits/{}/check-runs?per_page=100", c.sha),
        ])
        .output();
    let out = match out {
        Ok(o) if o.status.success() => o.stdout,
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            return step(
                name,
                State::Skipped,
                format!("gh: {}", err.lines().next().unwrap_or("")),
            );
        }
        Err(_) => return step(name, State::Skipped, "gh isn't installed"),
    };
    let v: Value = serde_json::from_slice(&out).unwrap_or_default();
    let runs: Vec<&Value> = v["check_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| !matches!(r["conclusion"].as_str(), Some("skipped" | "neutral")))
        .collect();
    if runs.is_empty() {
        return step(
            name,
            if c.pushed {
                State::Skipped
            } else {
                State::Waiting
            },
            "no checks",
        );
    }
    let failed: Vec<&str> = runs
        .iter()
        .filter(|r| {
            matches!(
                r["conclusion"].as_str(),
                Some("failure" | "timed_out" | "cancelled" | "action_required" | "startup_failure")
            )
        })
        .filter_map(|r| r["name"].as_str())
        .collect();
    let done = runs.iter().filter(|r| r["status"] == "completed").count();
    if !failed.is_empty() {
        step(name, State::Failed, format!("{} failed", failed.join(", ")))
    } else if done < runs.len() {
        step(
            name,
            State::Running,
            format!("{done}/{} checks done", runs.len()),
        )
    } else {
        step(name, State::Done, format!("{} checks passed", runs.len()))
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Follow {
    pub cluster: String,
    pub stage: String,
    pub app: String,
    pub namespace: String,
    /// How it's told the app runs the commit: `revision` (its git source) or `image`.
    pub by: &'static str,
    pub state: State,
    pub steps: Vec<Step>,
    /// What went wrong, in the cluster's words: a pod's problem, its last log lines.
    pub evidence: Vec<String>,
    /// `Deployment/ns/name`
    pub workloads: Vec<String>,
}

/// `ghcr.io/acme/api:main-3f2a9c1` → `3f2a9c1`: a hex part of the tag that looks like a commit.
fn tag_revision(image: &str) -> Option<&str> {
    let tag = image.split('@').next()?.rsplit_once(':')?.1;
    tag.split(['-', '_', '.']).find(|p| {
        (7..=40).contains(&p.len())
            && p.chars().all(|c| c.is_ascii_hexdigit())
            && p.chars().any(|c| c.is_ascii_alphabetic())
    })
}

fn image_tag(image: &str) -> &str {
    image
        .split('@')
        .next()
        .and_then(|i| i.rsplit_once(':'))
        .filter(|(_, t)| !t.contains('/'))
        .map_or("latest", |(_, t)| t)
}

/// Whether the app runs the commit, by its git revision or its images.
fn deployed(app: &App, c: &Commit, repo: Option<&Repo>) -> (Step, &'static str) {
    let name = "deployed";
    if app.ours == Some("source") {
        let Some(rev) = app.revision.as_deref() else {
            return (
                step(name, State::Waiting, "Argo CD hasn't compared it yet"),
                "revision",
            );
        };
        let short = &rev[..rev.len().min(7)];
        let op = app.operation.as_ref();
        let phase = op.and_then(|o| o["phase"].as_str()).unwrap_or("");
        let s = match c.relation(rev) {
            Rel::Has if app.sync == "Synced" => step(name, State::Done, format!("at {short}")),
            Rel::Has if phase == "Running" => {
                step(name, State::Running, format!("syncing {short}"))
            }
            Rel::Has if matches!(phase, "Failed" | "Error") => step(
                name,
                State::Failed,
                format!(
                    "sync failed: {}",
                    op.and_then(|o| o["message"].as_str()).unwrap_or(phase)
                ),
            ),
            Rel::Has if app.auto_sync => {
                step(name, State::Running, "out of sync; Argo CD will sync it")
            }
            Rel::Has => step(
                name,
                State::Waiting,
                format!(
                    "out of sync, and auto-sync is off: `vigie sync {}`",
                    app.name
                ),
            ),
            Rel::Behind(n) => step(
                name,
                State::Waiting,
                format!(
                    "Argo CD is at {short}, {n} behind; it looks at git every 3 min (`vigie refresh {}`)",
                    app.name
                ),
            ),
            Rel::Other => step(
                name,
                State::Unknown,
                format!(
                    "follows {}, which doesn't have it",
                    app.target_revision.as_deref().unwrap_or("HEAD")
                ),
            ),
        };
        return (s, "revision");
    }
    let ours: Vec<&String> = match repo {
        Some(r) if app.images.iter().any(|i| repo::image_named(r, i)) => app
            .images
            .iter()
            .filter(|i| repo::image_named(r, i))
            .collect(),
        _ => app.images.iter().collect(),
    };
    if let Some(i) = ours.iter().find(|i| image_tag(i).contains(&c.short)) {
        return (step(name, State::Done, image_tag(i).to_string()), "image");
    }
    let s = match ours.iter().find_map(|i| tag_revision(i).map(|r| (i, r))) {
        Some((i, r)) => match c.relation(r) {
            Rel::Has => step(name, State::Done, format!("{}, which has it", image_tag(i))),
            Rel::Behind(n) => step(
                name,
                State::Waiting,
                format!("runs {}, {n} behind", image_tag(i)),
            ),
            Rel::Other => step(name, State::Waiting, format!("runs {}", image_tag(i))),
        },
        None => step(
            name,
            State::Unknown,
            match ours.first() {
                Some(i) => format!("its images are tagged {}: no commit in it", image_tag(i)),
                None => "no images".into(),
            },
        ),
    };
    (s, "image")
}

struct PodNow {
    info: PodInfo,
    created: i64,
}

async fn pods_of(client: &kube::Client, w: &workloads::Workload) -> Result<Vec<PodNow>> {
    let Some(sel) = &w.selector else {
        return Ok(vec![]);
    };
    let list = Api::<Pod>::namespaced(client.clone(), &w.namespace)
        .list(&ListParams::default().labels(sel))
        .await
        .map_err(crate::kube::explain)?;
    Ok(list
        .items
        .iter()
        .filter(|p| p.metadata.deletion_timestamp.is_none())
        .map(|p| PodNow {
            info: pod_info(p),
            created: p
                .metadata
                .creation_timestamp
                .as_ref()
                .map_or(0, |t| t.0.as_second()),
        })
        .collect())
}

fn is_error(line: &str) -> bool {
    line.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|w| {
            matches!(
                w,
                "error"
                    | "panic"
                    | "panicked"
                    | "fatal"
                    | "exception"
                    | "traceback"
                    | "critical"
                    | "crit"
            )
        })
}

pub struct Cluster<'a> {
    pub name: &'a str,
    pub stage: &'a str,
    pub client: &'a kube::Client,
}

/// Where the commit is in one app: `resources` as `argo::get` lists them, `settle` in seconds.
pub async fn follow(
    k: &Cluster<'_>,
    app: &App,
    resources: &[Value],
    c: &Commit,
    built: &Step,
    repo: Option<&Repo>,
    settle: i64,
) -> Follow {
    let mut steps = vec![if c.pushed {
        step("pushed", State::Done, "")
    } else {
        step("pushed", State::Waiting, "not pushed yet")
    }];
    steps.push(built.clone());
    let (dep, by) = deployed(app, c, repo);
    let is_deployed = dep.state == State::Done;
    steps.push(dep);
    let mut evidence = vec![];
    let kinds = ["Deployment", "StatefulSet", "DaemonSet"];
    let names: Vec<(String, String, String)> = resources
        .iter()
        .filter_map(|r| {
            let kind = r["kind"].as_str().filter(|k| kinds.contains(k))?;
            let ns = r["namespace"].as_str().or(app.destination.as_deref())?;
            Some((
                kind.to_string(),
                ns.to_string(),
                r["name"].as_str()?.to_string(),
            ))
        })
        .collect();
    let workload_names = names
        .iter()
        .map(|(k, n, w)| format!("{k}/{n}/{w}"))
        .collect();
    if !is_deployed {
        steps.push(step("rolled out", State::Waiting, ""));
        steps.push(step("settled", State::Waiting, ""));
    } else {
        let (rollout, settled) = rollout(k, app, &names, c, by, settle, &mut evidence).await;
        steps.push(rollout);
        steps.push(settled);
    }
    let state = steps
        .iter()
        .filter(|s| s.state != State::Skipped)
        .find(|s| s.state != State::Done)
        .map_or(State::Done, |s| s.state);
    let state = if steps.iter().any(|s| s.state == State::Failed) {
        State::Failed
    } else {
        state
    };
    Follow {
        cluster: k.name.to_string(),
        stage: k.stage.to_string(),
        app: app.name.clone(),
        namespace: app.namespace.clone(),
        by,
        state,
        steps,
        evidence,
        workloads: workload_names,
    }
}

async fn rollout(
    k: &Cluster<'_>,
    app: &App,
    names: &[(String, String, String)],
    c: &Commit,
    by: &str,
    settle: i64,
    evidence: &mut Vec<String>,
) -> (Step, Step) {
    let mut waiting = vec![];
    let mut failed = vec![];
    let mut newest = 0;
    let mut pods: Vec<(String, PodNow)> = vec![];
    for (kind, ns, name) in names {
        let w = match workloads::workload(k.client, kind, ns, name).await {
            Ok(w) => w,
            Err(e) => {
                failed.push(format!("{name}: {e}"));
                continue;
            }
        };
        if w.updated < w.desired || w.ready < w.desired {
            waiting.push(format!(
                "{name} {}/{} ready, {} updated",
                w.ready, w.desired, w.updated
            ));
        }
        for p in w.problems.iter().filter(|p| {
            p.contains("ProgressDeadlineExceeded") || p.contains("exceeded its progress deadline")
        }) {
            failed.push(format!("{name}: {p}"));
        }
        for p in pods_of(k.client, &w).await.unwrap_or_default() {
            let runs_it = by != "image"
                || p.info
                    .containers
                    .iter()
                    .any(|x| image_tag(&x.image).contains(&c.short));
            if runs_it {
                newest = newest.max(p.created);
                pods.push((ns.clone(), p));
            }
        }
    }
    for (_, p) in &pods {
        if let Some(problem) = &p.info.problem {
            failed.push(format!("{}: {problem}", p.info.name));
        }
    }
    if !failed.is_empty() {
        evidence.extend(failed.iter().cloned());
        if let Some((ns, p)) = pods.iter().find(|(_, p)| p.info.problem.is_some()) {
            evidence.extend(last_lines(k.client, ns, &p.info).await);
        }
        let s = step("rolled out", State::Failed, failed.join("; "));
        return (s, step("settled", State::Waiting, ""));
    }
    if !waiting.is_empty() {
        return (
            step("rolled out", State::Running, waiting.join(", ")),
            step("settled", State::Waiting, ""),
        );
    }
    let rolled = step(
        "rolled out",
        State::Done,
        match names.len() {
            0 => "no workloads".to_string(),
            1 => format!(
                "{} pod{}",
                pods.len(),
                if pods.len() == 1 { "" } else { "s" }
            ),
            n => format!("{n} workloads, {} pods", pods.len()),
        },
    );
    if app.health == "Degraded" {
        let why = app
            .health_message
            .clone()
            .unwrap_or_else(|| "Degraded".into());
        evidence.push(why.clone());
        return (
            rolled,
            step("settled", State::Failed, format!("app is degraded: {why}")),
        );
    }
    let since = if newest > 0 { now() - newest } else { settle };
    let mut errors = vec![];
    for (ns, p) in &pods {
        let opts = LogOpts {
            since: Some(since.max(1)),
            tail: 2000,
            previous: false,
            container: None,
            grep: None,
        };
        if let Ok(lines) = workloads::logs(k.client, ns, std::slice::from_ref(&p.info), &opts).await
        {
            errors.extend(
                lines
                    .into_iter()
                    .filter(|l| is_error(&l.line))
                    .map(|l| format!("{}: {}", l.pod, l.line)),
            );
        }
    }
    let errs = match errors.len() {
        0 => "no errors in the logs".to_string(),
        1 => "1 error line in the logs".to_string(),
        n => format!("{n} error lines in the logs"),
    };
    evidence.extend(errors.iter().rev().take(5).rev().cloned());
    let settled = if since >= settle {
        step(
            "settled",
            State::Done,
            format!("up {}, no restarts, {errs}", age(since)),
        )
    } else {
        step(
            "settled",
            State::Running,
            format!("{} of {}, {errs}", age(since), age(settle)),
        )
    };
    (rolled, settled)
}

/// A failing pod's last words: its previous container's after a crash.
async fn last_lines(client: &kube::Client, ns: &str, p: &PodInfo) -> Vec<String> {
    let crashed = p.containers.iter().any(|c| c.restarts > 0);
    let opts = LogOpts {
        since: None,
        tail: 10,
        previous: crashed,
        container: None,
        grep: None,
    };
    workloads::logs(client, ns, std::slice::from_ref(p), &opts)
        .await
        .map(|ls| {
            ls.into_iter()
                .map(|l| format!("{}: {}", l.pod, l.line))
                .collect()
        })
        .unwrap_or_default()
}

/// Where a commit is in every app that deploys this repo on these clusters; a cluster that
/// can't be read is in the errors.
pub async fn everywhere(
    clusters: &[(String, crate::config::Cluster, kube::Client)],
    c: &Commit,
    repo: &Repo,
    settle: i64,
) -> Result<(Vec<Follow>, Vec<(String, String)>)> {
    let built = {
        let c = c.clone();
        tokio::task::spawn_blocking(move || ci(&c)).await?
    };
    let jobs = clusters.iter().map(|(name, cfg, client)| {
        let built = &built;
        async move {
            let k = Cluster {
                name,
                stage: &cfg.stage,
                client,
            };
            let apps = crate::argo::list(client, Some(repo)).await?;
            let mut out = vec![];
            for a in apps.iter().filter(|a| a.ours.is_some()) {
                let detail = crate::argo::get(client, &a.namespace, &a.name, Some(repo)).await?;
                let resources = detail["resources"].as_array().cloned().unwrap_or_default();
                out.push(follow(&k, a, &resources, c, built, Some(repo), settle).await);
            }
            anyhow::Ok(out)
        }
    });
    let (mut all, mut errors) = (vec![], vec![]);
    for ((name, _, _), r) in clusters.iter().zip(futures::future::join_all(jobs).await) {
        match r {
            Ok(f) => all.extend(f),
            Err(e) => errors.push((name.clone(), format!("{e:#}"))),
        }
    }
    Ok((all, errors))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisions_in_tags() {
        assert_eq!(
            tag_revision("ghcr.io/acme/api:main-3f2a9c1"),
            Some("3f2a9c1")
        );
        assert_eq!(
            tag_revision("ghcr.io/acme/api:sha-3f2a9c1e"),
            Some("3f2a9c1e")
        );
        assert_eq!(tag_revision("ghcr.io/acme/api:1.4.2"), None);
        assert_eq!(tag_revision("ghcr.io/acme/api:20240101"), None);
        assert_eq!(tag_revision("localhost:5000/api"), None);
        assert_eq!(image_tag("localhost:5000/api"), "latest");
        assert_eq!(image_tag("api:3f2a9c1@sha256:ab"), "3f2a9c1");
    }

    #[test]
    fn error_lines() {
        assert!(is_error("level=error msg=boom"));
        assert!(is_error(r#"{"level":"ERROR","msg":"x"}"#));
        assert!(is_error("thread 'main' panicked"));
        assert!(!is_error("served 200, 0 errors"));
        assert!(!is_error("error_count=0"));
    }
}
