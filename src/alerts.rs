//! What should raise an alert right now, each with a stable key: herdr's panel compares one
//! check with the last and notifies about the new keys (and the gone ones, when resolved).

use crate::config::{Alerts, Cluster, Endpoint};
use crate::repo::Repo;
use crate::{argo, obs, workloads};
use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize, Clone, Debug)]
pub struct Alert {
    pub key: String,
    pub cluster: String,
    pub stage: String,
    /// error, warning
    pub level: &'static str,
    pub title: String,
    pub body: String,
    /// What a click opens: {kind: app|workload, ns, name, wkind?}
    pub target: Value,
    pub ours: bool,
    pub sound: bool,
}

fn severity_rank(s: &str) -> u8 {
    match s.to_lowercase().as_str() {
        "critical" | "error" | "page" => 3,
        "warning" | "warn" => 2,
        "info" | "none" => 1,
        _ => 2,
    }
}

/// Firing Prometheus alerts, with their annotations when the backend serves `/api/v1/alerts`.
async fn firing(client: &kube::Client, ep: &Endpoint) -> Result<Vec<Value>> {
    if let Ok(text) = obs::get(client, ep, "/api/v1/alerts").await
        && let Ok(v) = serde_json::from_str::<Value>(&text)
        && v["status"] == "success"
    {
        return Ok(v["data"]["alerts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| a["state"] == "firing")
            .cloned()
            .collect());
    }
    Ok(obs::instant(client, ep, r#"ALERTS{alertstate="firing"}"#)
        .await?
        .into_iter()
        .map(|s| json!({ "labels": s.labels, "annotations": {} }))
        .collect())
}

pub async fn check(
    name: &str,
    c: &Cluster,
    client: &kube::Client,
    cfg: &Alerts,
    here: Option<&Repo>,
) -> Result<Vec<Alert>> {
    let stage_alerts = cfg.stages.contains(&c.stage);
    let sound = cfg.sound.contains(&c.stage);
    let mut out = vec![];
    let mut push = |key: String,
                    level,
                    title: String,
                    body: String,
                    target: Value,
                    ours: bool,
                    muted: bool| {
        if (stage_alerts || ours) && !muted {
            out.push(Alert {
                key: format!("{name}:{key}"),
                cluster: name.into(),
                stage: c.stage.clone(),
                level,
                title,
                body,
                target,
                ours,
                sound,
            });
        }
    };
    let (pods, all) = tokio::join!(
        workloads::pods(client, None, None),
        workloads::workloads(client, None)
    );
    let problem_pods: Vec<workloads::PodInfo> =
        pods?.into_iter().filter(|p| p.problem.is_some()).collect();
    let pod_problem = |ns: &str, prefix: &str| {
        problem_pods
            .iter()
            .find(|p| {
                p.namespace == ns
                    && (prefix.is_empty() || p.name.starts_with(&format!("{prefix}-")))
            })
            .and_then(|p| p.problem.clone())
    };
    // Namespaces an alert already speaks for: their workloads and Kubernetes' alerts add nothing.
    let mut covered: Vec<String> = vec![];
    let mut app_namespaces: Vec<String> = vec![];
    if c.argocd.is_some() {
        for a in argo::list(client, here).await.unwrap_or_default() {
            let ns = a.destination.clone().unwrap_or_default();
            let muted = cfg.muted(&[
                &a.name,
                &format!("{}/{}", a.namespace, a.name),
                &format!("{ns}/{}", a.name),
            ]);
            let target = json!({ "kind": "app", "ns": a.namespace, "name": a.name });
            let ours = a.ours.is_some();
            let detail = a
                .health_message
                .clone()
                .or_else(|| pod_problem(&ns, ""))
                .unwrap_or_default();
            if matches!(a.health.as_str(), "Degraded" | "Missing") {
                app_namespaces.push(ns.clone());
                push(
                    format!("app:{}/{}:health", a.namespace, a.name),
                    "error",
                    format!("{} is {} on {name}", a.name, a.health),
                    detail.clone(),
                    target.clone(),
                    ours,
                    muted,
                );
            }
            if a.operation
                .as_ref()
                .is_some_and(|o| matches!(o["phase"].as_str(), Some("Failed" | "Error")))
            {
                let msg = a
                    .operation
                    .as_ref()
                    .and_then(|o| o["message"].as_str())
                    .unwrap_or("")
                    .to_string();
                push(
                    format!("app:{}/{}:sync", a.namespace, a.name),
                    "error",
                    format!("{}'s sync failed on {name}", a.name),
                    msg,
                    target.clone(),
                    ours,
                    muted,
                );
            }
            if cfg.out_of_sync && a.auto_sync && a.sync == "OutOfSync" {
                push(
                    format!("app:{}/{}:outofsync", a.namespace, a.name),
                    "warning",
                    format!("{} is out of sync on {name}", a.name),
                    a.conditions
                        .first()
                        .and_then(|c| c["message"].as_str())
                        .unwrap_or("")
                        .to_string(),
                    target,
                    ours,
                    muted,
                );
            }
        }
    }
    covered.extend(app_namespaces.iter().cloned());
    for w in all?.into_iter().filter(|w| !w.problems.is_empty()) {
        if app_namespaces.contains(&w.namespace)
            || w.problems
                .iter()
                .all(|p| p == "suspended" || p == "rollout paused")
        {
            continue;
        }
        covered.push(w.namespace.clone());
        let muted = cfg.muted(&[&w.name, &format!("{}/{}", w.namespace, w.name)]);
        let body = pod_problem(&w.namespace, &w.name).unwrap_or_else(|| w.problems.join(" · "));
        let ours = here.is_some_and(|r| crate::repo::matches(r, &w.name, &[], &w.images).is_some());
        push(
            format!("workload:{}/{}/{}", w.kind, w.namespace, w.name),
            "error",
            format!("{} is failing on {name}", w.name),
            body,
            json!({ "kind": "workload", "wkind": w.kind, "ns": w.namespace, "name": w.name }),
            ours,
            muted,
        );
    }
    if cfg.prometheus
        && let Some(ep) = &c.metrics
    {
        let min = severity_rank(&cfg.severity);
        // Kubernetes' own alerts about pods and workloads say what vigie already does.
        const WORKLOAD_ALERTS: &[&str] = &[
            "KubePod",
            "KubeDeployment",
            "KubeStatefulSet",
            "KubeDaemonSet",
            "KubeJob",
            "KubeContainer",
            "KubeHpa",
        ];
        struct Group {
            alertname: String,
            ns: String,
            body: String,
            subjects: Vec<String>,
            severity: String,
            instances: Vec<Value>,
        }
        let mut groups: Vec<Group> = vec![];
        for a in firing(client, ep).await.unwrap_or_default() {
            let l = &a["labels"];
            let alertname = l["alertname"].as_str().unwrap_or("").to_string();
            let severity = l["severity"].as_str().unwrap_or("warning").to_string();
            if matches!(alertname.as_str(), "Watchdog" | "InfoInhibitor")
                || severity_rank(&severity) < min
            {
                continue;
            }
            let ns = l["namespace"].as_str().unwrap_or("").to_string();
            if covered.contains(&ns) && WORKLOAD_ALERTS.iter().any(|p| alertname.starts_with(p)) {
                continue;
            }
            let subject = [
                "pod",
                "deployment",
                "statefulset",
                "daemonset",
                "job_name",
                "resource_name",
                "service",
                "instance",
            ]
            .iter()
            .find_map(|k| l[*k].as_str())
            .unwrap_or("")
            .to_string();
            if cfg.muted(&[&alertname, &format!("{ns}/{subject}"), &subject]) {
                continue;
            }
            let body = a["annotations"]["summary"]
                .as_str()
                .or(a["annotations"]["description"].as_str())
                .or(a["annotations"]["message"].as_str())
                .unwrap_or("")
                .to_string();
            let instance = json!({ "labels": a["labels"], "annotations": a["annotations"], "active_at": a["activeAt"], "value": a["value"] });
            match groups
                .iter_mut()
                .find(|g| g.alertname == alertname && g.ns == ns)
            {
                Some(g) => {
                    if !subject.is_empty() {
                        g.subjects.push(subject);
                    }
                    if severity_rank(&severity) > severity_rank(&g.severity) {
                        g.severity = severity;
                    }
                    if g.instances.len() < 20 {
                        g.instances.push(instance);
                    }
                }
                None => groups.push(Group {
                    alertname,
                    ns,
                    body,
                    subjects: if subject.is_empty() {
                        vec![]
                    } else {
                        vec![subject]
                    },
                    severity,
                    instances: vec![instance],
                }),
            }
        }
        for g in groups {
            let where_ = if g.ns.is_empty() {
                String::new()
            } else {
                format!(" in {}", g.ns)
            };
            let what = match g.subjects.as_slice() {
                [] => String::new(),
                [one] => one.clone(),
                many => format!("{} and {} more", many[0], many.len() - 1),
            };
            let body = [g.body, what]
                .into_iter()
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            push(
                format!("prom:{}:{}", g.alertname, g.ns),
                if severity_rank(&g.severity) >= 3 {
                    "error"
                } else {
                    "warning"
                },
                format!("{}{where_} on {name}", g.alertname),
                body,
                json!({
                    "kind": "alert", "ns": g.ns, "name": g.subjects.first(), "alertname": g.alertname,
                    "severity": g.severity, "instances": g.instances,
                }),
                false,
                false,
            );
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severities() {
        assert!(severity_rank("critical") > severity_rank("warning"));
        assert!(severity_rank("info") < severity_rank("warning"));
        assert_eq!(severity_rank("unknown-thing"), severity_rank("warning"));
    }
}
