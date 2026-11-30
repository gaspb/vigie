//! `why`: what's wrong with an app or a workload, gathered in one go — Argo CD's view, the
//! workloads' state, the pods' last words, recent warnings.

use crate::workloads::{self, LogOpts, Workload};
use crate::{argo, kube::now};
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize, Default, Debug)]
pub struct Report {
    pub subject: String,
    pub findings: Vec<Finding>,
    /// The last lines of containers that crashed or aren't ready.
    pub logs: Vec<Excerpt>,
    pub healthy: bool,
}

#[derive(Serialize, Debug)]
pub struct Finding {
    pub level: &'static str,
    pub text: String,
}

#[derive(Serialize, Debug)]
pub struct Excerpt {
    pub pod: String,
    pub container: String,
    pub previous: bool,
    pub lines: Vec<String>,
}

impl Report {
    fn add(&mut self, level: &'static str, text: impl Into<String>) {
        let text = text.into();
        if !self.findings.iter().any(|f| f.text == text) {
            self.findings.push(Finding { level, text });
        }
    }

    /// Whether a finding already says this: an event repeating a pod's state (`Error:
    /// ImagePullBackOff`), or its image, adds nothing.
    fn says(&self, message: &str) -> bool {
        let core = message.trim_start_matches("Error: ").trim();
        let quoted = core.split('"').nth(1).filter(|q| q.len() > 3);
        if !core.contains(' ') && self.findings.iter().any(|f| f.text.starts_with("pod ")) {
            return true;
        }
        self.findings.iter().any(|f| {
            f.text.contains(core)
                || quoted.is_some_and(|q| f.text.contains(q) && core.contains("pull"))
        })
    }

    pub fn text(&self) -> String {
        let mut out = format!("{}\n", self.subject);
        if self.findings.is_empty() {
            out.push_str("  nothing wrong found\n");
        }
        for f in &self.findings {
            let mark = match f.level {
                "error" => "✗",
                "warn" => "!",
                _ => "·",
            };
            out.push_str(&format!("  {mark} {}\n", f.text));
        }
        for e in &self.logs {
            out.push_str(&format!(
                "\n  {}/{}{}:\n",
                e.pod,
                e.container,
                if e.previous {
                    " (before its last restart)"
                } else {
                    ""
                }
            ));
            for l in &e.lines {
                out.push_str(&format!("    {l}\n"));
            }
        }
        out
    }
}

async fn workload_into(
    client: &kube::Client,
    w: &Workload,
    r: &mut Report,
    excerpts: &mut usize,
) -> Result<()> {
    let label = format!("{}/{}", w.kind, w.name);
    for p in &w.problems {
        r.add("error", format!("{label}: {p}"));
    }
    let pods = workloads::workload_pods(client, w).await?;
    for p in pods.iter().filter(|p| p.problem.is_some()) {
        r.add(
            if p.status == "Running" {
                "warn"
            } else {
                "error"
            },
            format!("pod {}: {}", p.name, p.problem.clone().unwrap_or_default()),
        );
        if *excerpts >= 3 {
            continue;
        }
        for c in p
            .containers
            .iter()
            .filter(|c| !c.ready || c.last_reason.is_some())
        {
            if c.reason
                .as_deref()
                .is_some_and(|x| x.contains("Image") || x.contains("Config"))
            {
                continue;
            }
            let previous = c.restarts > 0
                && (c.state != "running" || c.last_exit_code.is_some_and(|x| x != 0));
            let o = LogOpts {
                since: None,
                tail: 25,
                previous,
                container: Some(c.name.clone()),
                grep: None,
            };
            if let Ok(lines) =
                workloads::logs(client, &w.namespace, std::slice::from_ref(p), &o).await
                && !lines.is_empty()
            {
                let lines: Vec<String> = lines.into_iter().map(|l| l.line).collect();
                if r.logs
                    .iter()
                    .any(|e| e.container == c.name && e.lines == lines)
                {
                    continue;
                }
                r.logs.push(Excerpt {
                    pod: p.name.clone(),
                    container: c.name.clone(),
                    previous,
                    lines,
                });
                *excerpts += 1;
            }
        }
    }
    let events = workloads::events(client, Some(&w.namespace), Some(&w.name), 1800)
        .await
        .unwrap_or_default();
    for e in events.iter().filter(|e| e.warning).take(6) {
        let backoff_known =
            e.reason == "BackOff" && r.findings.iter().any(|f| f.text.contains("BackOff"));
        if backoff_known || r.says(&e.message) {
            continue;
        }
        r.add(
            "warn",
            format!(
                "{} {} ({}×, {} ago): {}",
                e.object, e.reason, e.count, e.age, e.message
            ),
        );
    }
    if r.findings.is_empty() && !pods.is_empty() {
        let restarts: i32 = pods.iter().map(|p| p.restarts).sum();
        r.add(
            "info",
            format!(
                "{label}: {} pod{} ready, {restarts} restart{} in total",
                pods.len(),
                if pods.len() == 1 { "" } else { "s" },
                if restarts == 1 { "" } else { "s" }
            ),
        );
    }
    Ok(())
}

pub async fn workload(client: &kube::Client, kind: &str, ns: &str, name: &str) -> Result<Report> {
    let w = workloads::workload(client, kind, ns, name).await?;
    let mut r = Report {
        subject: format!("{kind} {ns}/{name}"),
        ..Default::default()
    };
    workload_into(client, &w, &mut r, &mut 0).await?;
    r.healthy = !r.findings.iter().any(|f| f.level != "info");
    Ok(r)
}

pub async fn app(client: &kube::Client, ns: &str, name: &str) -> Result<Report> {
    let detail = argo::get(client, ns, name, None).await?;
    let a = &detail["app"];
    let mut r = Report {
        subject: format!(
            "app {name}: {} · {}",
            a["sync"].as_str().unwrap_or("?"),
            a["health"].as_str().unwrap_or("?")
        ),
        ..Default::default()
    };
    if let Some(op) = a["operation"].as_object()
        && matches!(
            op.get("phase").and_then(Value::as_str),
            Some("Failed" | "Error")
        )
    {
        r.add(
            "error",
            format!(
                "last sync failed: {}",
                op.get("message").and_then(Value::as_str).unwrap_or("")
            ),
        );
    }
    if let Some(m) = a["health_message"].as_str() {
        r.add("warn", format!("health: {m}"));
    }
    for c in a["conditions"].as_array().into_iter().flatten() {
        r.add(
            "warn",
            format!(
                "{}: {}",
                c["type"].as_str().unwrap_or(""),
                c["message"].as_str().unwrap_or("")
            ),
        );
    }
    for f in detail["failed_resources"].as_array().into_iter().flatten() {
        r.add(
            "error",
            format!(
                "{}/{} {}: {}",
                f["kind"].as_str().unwrap_or(""),
                f["name"].as_str().unwrap_or(""),
                f["status"].as_str().unwrap_or(""),
                f["message"].as_str().unwrap_or("")
            ),
        );
    }
    let resources = detail["resources"].as_array().cloned().unwrap_or_default();
    for res in &resources {
        let health = res["health"].as_str().unwrap_or("");
        if !health.is_empty() && !["Healthy", "Suspended"].contains(&health) {
            let msg = res["message"]
                .as_str()
                .map(|m| format!(": {m}"))
                .unwrap_or_default();
            r.add(
                if health == "Progressing" {
                    "warn"
                } else {
                    "error"
                },
                format!(
                    "{}/{} is {health}{msg}",
                    res["kind"].as_str().unwrap_or(""),
                    res["name"].as_str().unwrap_or("")
                ),
            );
        }
        if res["status"] == "OutOfSync" {
            r.add(
                "warn",
                format!(
                    "{}/{} differs from git",
                    res["kind"].as_str().unwrap_or(""),
                    res["name"].as_str().unwrap_or("")
                ),
            );
        }
    }
    let mut kinds: Vec<&Value> = resources
        .iter()
        .filter(|x| {
            ["Deployment", "StatefulSet", "DaemonSet", "CronJob"]
                .contains(&x["kind"].as_str().unwrap_or(""))
        })
        .collect();
    kinds.sort_by_key(|x| x["health"] == "Healthy");
    let mut excerpts = 0;
    for res in kinds.into_iter().take(6) {
        let (Some(kind), Some(rns), Some(rname)) = (
            res["kind"].as_str(),
            res["namespace"].as_str(),
            res["name"].as_str(),
        ) else {
            continue;
        };
        if let Ok(w) = workloads::workload(client, kind, rns, rname).await {
            let _ = workload_into(client, &w, &mut r, &mut excerpts).await;
        }
    }
    if let Some(at) = a["reconciled_at"].as_str()
        && let Ok(t) = at.parse::<k8s_openapi::jiff::Timestamp>()
        && now() - t.as_second() > 600
    {
        r.add(
            "warn",
            format!(
                "Argo CD last compared it with git {} ago",
                crate::kube::age(now() - t.as_second())
            ),
        );
    }
    r.healthy = !r.findings.iter().any(|f| f.level != "info");
    Ok(r)
}
