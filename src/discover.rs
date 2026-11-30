//! What a cluster has: Argo CD, a Prometheus-compatible metrics backend, a log backend. Found by
//! looking at its services and asking each candidate a question it should answer.

use crate::config::{Argo, Endpoint};
use crate::obs;
use anyhow::{Context, Result};
use k8s_openapi::api::core::v1::Service;
use kube::api::{Api, ListParams};
use serde::Serialize;
use std::time::Duration;

#[derive(Serialize, Default, Debug)]
pub struct Found {
    pub argocd: Option<Argo>,
    pub metrics: Option<Endpoint>,
    pub logs: Option<Endpoint>,
    pub grafana: Option<Endpoint>,
    /// What was tried and why it didn't fit, for when nothing is found.
    pub notes: Vec<String>,
}

struct Candidate {
    score: u32,
    ep: Endpoint,
}

fn ports(s: &Service) -> Vec<i32> {
    s.spec
        .as_ref()
        .and_then(|x| x.ports.as_ref())
        .map(|ps| ps.iter().map(|p| p.port).collect())
        .unwrap_or_default()
}

fn endpoint(kind: &str, ns: &str, name: &str, port: i32, path: &str) -> Endpoint {
    Endpoint {
        kind: kind.into(),
        service: Some(format!("{ns}/{name}:{port}")),
        path: path.into(),
        ..Default::default()
    }
}

/// Metrics candidates among services, best first.
fn metrics_candidates(services: &[Service]) -> Vec<Candidate> {
    let mut out = vec![];
    for s in services {
        let (Some(ns), Some(name)) = (s.metadata.namespace.as_deref(), s.metadata.name.as_deref())
        else {
            continue;
        };
        let ps = ports(s);
        let has = |p: i32| ps.contains(&p);
        let first_of = |want: &[i32]| want.iter().copied().find(|p| ps.contains(p));
        let n = name.to_lowercase();
        let mut push = |score, kind: &str, port: i32, path: &str| {
            out.push(Candidate {
                score,
                ep: endpoint(kind, ns, name, port, path),
            })
        };
        if n.contains("thanos") && n.contains("query") && !n.contains("grpc") {
            if let Some(p) = first_of(&[9090, 10902]) {
                push(100, "thanos", p, "");
            }
        } else if n.contains("mimir")
            && (n.contains("query-frontend") || n.contains("gateway") || n.contains("nginx"))
        {
            if let Some(p) = first_of(&[8080, 80]) {
                push(98, "mimir", p, "/prometheus");
            }
        } else if n.starts_with("vmselect") {
            if has(8481) {
                push(97, "victoriametrics", 8481, "/select/0/prometheus");
            }
        } else if n.starts_with("vmsingle")
            || (n.contains("victoria-metrics") && n.contains("single"))
        {
            if let Some(p) = first_of(&[8429, 8428]) {
                push(96, "victoriametrics", p, "");
            }
        } else if n == "prometheus-operated" {
            if has(9090) {
                push(95, "prometheus", 9090, "");
            }
        } else if n.contains("prometheus")
            && ![
                "operator",
                "node-exporter",
                "alertmanager",
                "pushgateway",
                "adapter",
                "blackbox",
                "kube-state",
                "coredns",
                "kubelet",
                "etcd",
                "scheduler",
                "controller-manager",
                "proxy",
            ]
            .iter()
            .any(|x| n.contains(x))
            && let Some(p) = first_of(&[9090, 80])
        {
            push(80, "prometheus", p, "");
        }
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.score));
    out
}

fn log_candidates(services: &[Service]) -> Vec<Candidate> {
    let mut out = vec![];
    for s in services {
        let (Some(ns), Some(name)) = (s.metadata.namespace.as_deref(), s.metadata.name.as_deref())
        else {
            continue;
        };
        let ps = ports(s);
        let first_of = |want: &[i32]| want.iter().copied().find(|p| ps.contains(p));
        let n = name.to_lowercase();
        let mut push = |score, kind: &str, port: i32| {
            out.push(Candidate {
                score,
                ep: endpoint(kind, ns, name, port, ""),
            })
        };
        if n.contains("loki")
            && ![
                "canary",
                "memberlist",
                "headless",
                "chunks-cache",
                "results-cache",
                "backend",
                "write",
                "ingester",
                "distributor",
                "compactor",
                "index-gateway",
            ]
            .iter()
            .any(|x| n.contains(x))
        {
            let score = if n.contains("gateway") {
                100
            } else if n.contains("query-frontend") {
                95
            } else if n.contains("read") {
                90
            } else {
                85
            };
            if let Some(p) = first_of(&[80, 3100, 8080]) {
                push(score, "loki", p);
            }
        } else if (n.contains("victoria-logs")
            || n.starts_with("vlsingle")
            || n.starts_with("vlselect"))
            && let Some(p) = first_of(&[9428, 9471])
        {
            push(90, "victorialogs", p);
        }
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.score));
    out
}

async fn answers_promql(client: &kube::Client, ep: &Endpoint) -> Result<()> {
    obs::instant(client, ep, "vector(1)").await.map(|_| ())
}

/// Whether the log backend answers; for Loki, its label names too.
async fn answers_logs(client: &kube::Client, ep: &Endpoint) -> Result<Option<[String; 2]>> {
    if ep.kind == "victorialogs" {
        obs::get(client, ep, "/select/logsql/query?query=*&limit=1").await?;
        return Ok(None);
    }
    let text = obs::get(client, ep, "/loki/api/v1/labels").await?;
    let v: serde_json::Value = serde_json::from_str(&text)?;
    anyhow::ensure!(v["status"] == "success", "not a Loki answer");
    let names: Vec<&str> = v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str())
        .collect();
    Ok(loki_labels(&names))
}

/// Loki's namespace and pod labels when they aren't `namespace` and `pod`.
fn loki_labels(names: &[&str]) -> Option<[String; 2]> {
    let has = |n| names.contains(&n);
    (!has("namespace") && has("k8s_namespace_name") && has("k8s_pod_name"))
        .then(|| ["k8s_namespace_name".into(), "k8s_pod_name".into()])
}

/// A metrics URL set by hand, if it answers PromQL.
pub async fn metrics_url(client: &kube::Client, url: &str) -> Result<Endpoint> {
    let ep = Endpoint {
        kind: "prometheus".into(),
        url: Some(url.into()),
        ..Default::default()
    };
    answers_promql(client, &ep)
        .await
        .with_context(|| format!("{url} doesn't answer PromQL"))?;
    Ok(ep)
}

/// A logs URL set by hand: Loki or VictoriaLogs, whichever answers.
pub async fn logs_url(client: &kube::Client, url: &str) -> Result<Endpoint> {
    let mut errors = vec![];
    for kind in ["loki", "victorialogs"] {
        let ep = Endpoint {
            kind: kind.into(),
            url: Some(url.into()),
            ..Default::default()
        };
        match answers_logs(client, &ep).await {
            Ok(labels) => return Ok(Endpoint { labels, ..ep }),
            Err(e) => errors.push(format!("{kind}: {e:#}")),
        }
    }
    anyhow::bail!(
        "{url} answers neither as Loki nor as VictoriaLogs ({})",
        errors.join("; ")
    )
}

/// The namespaces holding Argo CD Applications, if the CRD is there and readable.
async fn argocd(client: &kube::Client, notes: &mut Vec<String>) -> Option<Argo> {
    let apps: Api<kube::api::DynamicObject> =
        Api::all_with(client.clone(), &crate::argo::resource());
    match apps.list(&ListParams::default()).await {
        Ok(list) => {
            let mut namespaces: Vec<String> = list
                .items
                .iter()
                .filter_map(|a| a.metadata.namespace.clone())
                .collect();
            namespaces.sort();
            namespaces.dedup();
            if namespaces.is_empty() {
                notes.push("Argo CD: the Application CRD is there, but no Application yet".into());
                namespaces.push("argocd".into());
            }
            Some(Argo { namespaces })
        }
        Err(kube::Error::Api(s)) if s.code == 404 => {
            notes.push("Argo CD: not installed (no Application CRD)".into());
            None
        }
        Err(e) => {
            notes.push(format!(
                "Argo CD: cannot list Applications: {}",
                crate::kube::explain(e)
            ));
            None
        }
    }
}

const PROBE: Duration = Duration::from_secs(8);

/// The first candidate (by preference) that answers, probing them all at once, each for at most
/// PROBE (the probe gives the endpoint to keep); and why the others didn't.
async fn first_answering<F, Fut>(
    candidates: Vec<Candidate>,
    what: &str,
    probe: F,
) -> (Option<Endpoint>, Vec<String>)
where
    F: Fn(Endpoint) -> Fut,
    Fut: std::future::Future<Output = Result<Endpoint>>,
{
    let checks = candidates.into_iter().map(|c| {
        let p = probe(c.ep.clone());
        async move {
            let r = match tokio::time::timeout(PROBE, p).await {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!("no answer in {}s", PROBE.as_secs())),
            };
            (c.ep, r)
        }
    });
    let mut found = None;
    let mut notes = vec![];
    for (ep, r) in futures::future::join_all(checks).await {
        match r {
            Ok(ep) if found.is_none() => {
                // It answered only through a port-forward: say so, so later runs go straight there.
                let forward =
                    ep.forward || ep.service.as_deref().is_some_and(crate::forward::known);
                found = Some(Endpoint { forward, ..ep });
            }
            Ok(_) => {}
            Err(e) => notes.push(format!("{what}: {} doesn't answer: {e}", ep.describe())),
        }
    }
    (found, notes)
}

/// Each step has a time limit, so a slow API server or an unreachable service can't hold it up.
pub async fn discover(client: &kube::Client) -> Result<Found> {
    discover_with(client, false).await
}

/// `progress`: each step and how long it took, on stderr (for `vigie add` in a terminal).
pub async fn discover_with(client: &kube::Client, progress: bool) -> Result<Found> {
    let start = std::time::Instant::now();
    let step = |what: &str| {
        if progress {
            eprintln!("  {:>5.1}s  {what}", start.elapsed().as_secs_f32());
        }
    };
    let mut found = Found::default();
    step("listing services");
    let services = tokio::time::timeout(
        Duration::from_secs(20),
        Api::<Service>::all(client.clone()).list(&ListParams::default()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the API server didn't list the services in 20s"))?
    .map_err(crate::kube::explain)?
    .items;
    let mut argo_notes = vec![];
    let argo = async {
        match tokio::time::timeout(Duration::from_secs(15), argocd(client, &mut argo_notes)).await {
            Ok(a) => a,
            Err(_) => {
                argo_notes.push("Argo CD: listing Applications took more than 15s".into());
                None
            }
        }
    };
    let metrics = first_answering(metrics_candidates(&services), "metrics", |ep| async move {
        answers_promql(client, &ep).await.map(|()| ep)
    });
    let logs = first_answering(log_candidates(&services), "logs", |ep| async move {
        let labels = answers_logs(client, &ep).await?;
        Ok(Endpoint { labels, ..ep })
    });
    let grafana = crate::grafana::find(client, &services);
    let (argocd, (metrics, metric_notes), (logs, log_notes), grafana) =
        tokio::join!(argo, metrics, logs, grafana);
    step("done");
    found.argocd = argocd;
    found.grafana = grafana;
    found.notes.extend(argo_notes);
    found.metrics = metrics;
    found.logs = logs;
    if found.metrics.is_none() {
        found.notes.extend(metric_notes);
        found.notes.push("metrics: no Prometheus-compatible service answered (Prometheus, VictoriaMetrics, Thanos, Mimir); CPU and memory charts need one".into());
    }
    if found.logs.is_none() {
        found.notes.extend(log_notes);
        found.notes.push("logs: no Loki or VictoriaLogs answered; logs come from the pods themselves (live, no history)".into());
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{ServicePort, ServiceSpec};

    fn svc(ns: &str, name: &str, ports: &[i32]) -> Service {
        Service {
            metadata: kube::api::ObjectMeta {
                namespace: Some(ns.into()),
                name: Some(name.into()),
                ..Default::default()
            },
            spec: Some(ServiceSpec {
                ports: Some(
                    ports
                        .iter()
                        .map(|&port| ServicePort {
                            port,
                            ..Default::default()
                        })
                        .collect(),
                ),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn lokis_label_names() {
        assert_eq!(loki_labels(&["namespace", "pod", "k8s_pod_name"]), None);
        assert_eq!(
            loki_labels(&["k8s_namespace_name", "k8s_pod_name", "service_name"]),
            Some(["k8s_namespace_name".into(), "k8s_pod_name".into()])
        );
        assert_eq!(loki_labels(&["job"]), None);
    }

    #[test]
    fn prefers_global_query_layers() {
        let all = vec![
            svc(
                "monitoring",
                "kps-kube-prometheus-stack-prometheus",
                &[9090, 8080],
            ),
            svc("monitoring", "prometheus-operated", &[9090]),
            svc("monitoring", "kps-prometheus-node-exporter", &[9100]),
            svc("monitoring", "kps-kube-prometheus-stack-operator", &[443]),
            svc("thanos", "thanos-query", &[10902, 10901]),
        ];
        let c = metrics_candidates(&all);
        let names: Vec<_> = c.iter().map(|c| c.ep.service.clone().unwrap()).collect();
        assert_eq!(
            names,
            vec![
                "thanos/thanos-query:10902",
                "monitoring/prometheus-operated:9090",
                "monitoring/kps-kube-prometheus-stack-prometheus:9090",
            ]
        );
    }

    #[test]
    fn finds_vm_and_loki() {
        let all = vec![
            svc("vm", "vmselect-main", &[8481]),
            svc("logging", "loki-gateway", &[80]),
            svc("logging", "loki-memberlist", &[7946]),
            svc("logging", "loki", &[3100, 9095]),
            svc("logging", "loki-canary", &[3500]),
        ];
        let m = metrics_candidates(&all);
        assert_eq!(m[0].ep.path, "/select/0/prometheus");
        let l = log_candidates(&all);
        let names: Vec<_> = l.iter().map(|c| c.ep.service.clone().unwrap()).collect();
        assert_eq!(names, vec!["logging/loki-gateway:80", "logging/loki:3100"]);
    }
}
