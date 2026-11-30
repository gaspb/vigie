//! Metrics (PromQL) and logs (LogQL, LogsQL), through the API server's service proxy (or a
//! port-forward when the API server can't reach the service): the kubeconfig's credentials are enough.

use crate::config::Endpoint;
use crate::forward;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub fn query_string(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The API server path that proxies to `ns/name:port`.
pub fn proxy_path(service: &str, https: bool) -> Result<String> {
    let (ns, rest) = service
        .split_once('/')
        .context("service should be namespace/name:port")?;
    let (name, port) = rest.split_once(':').unwrap_or((rest, ""));
    let scheme = if https { "https:" } else { "" };
    let port = if port.is_empty() {
        String::new()
    } else {
        format!(":{port}")
    };
    Ok(format!(
        "/api/v1/namespaces/{ns}/services/{scheme}{name}{port}/proxy"
    ))
}

/// GET `path` (with its query) on the endpoint.
pub async fn get(client: &kube::Client, ep: &Endpoint, path: &str) -> Result<String> {
    if let Some(base) = &ep.url {
        let url = format!("{}{}{}", base.trim_end_matches('/'), ep.path, path);
        return tokio::task::spawn_blocking(move || -> Result<String> {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(30)))
                .http_status_as_error(false)
                .build()
                .into();
            let mut res = agent.get(&url).call()?;
            let status = res.status().as_u16();
            let body = res.body_mut().read_to_string()?;
            if status >= 400 {
                bail!(
                    "{url} answered {status}: {}",
                    body.chars().take(300).collect::<String>()
                );
            }
            Ok(body)
        })
        .await?;
    }
    let svc = ep
        .service
        .as_deref()
        .context("endpoint has neither service nor url")?;
    let rel = format!("{}{}", ep.path, path);
    let forward = || async {
        tokio::time::timeout(Duration::from_secs(30), forward::get(client, svc, &rel))
            .await
            .with_context(|| format!("{svc} did not answer in 30s (port-forward)"))?
    };
    if !ep.https && (ep.forward || forward::known(svc)) {
        return forward().await;
    }
    let full = format!("{}{rel}", proxy_path(svc, ep.https)?);
    let req = http::Request::get(&full).body(vec![])?;
    let res = tokio::time::timeout(Duration::from_secs(30), client.request_text(req))
        .await
        .with_context(|| format!("{svc} did not answer in 30s"))?;
    // 502/503: the API server could not reach it; a port-forward goes through the kubelet instead.
    if let Err(kube::Error::Api(s)) = &res
        && (s.code == 502 || s.code == 503)
        && !ep.https
    {
        return match forward().await {
            Ok(text) => {
                forward::remember(svc);
                Ok(text)
            }
            Err(e) => bail!(
                "the API server cannot reach {svc} ({}), nor a port-forward to its pod: {e:#}",
                s.message
            ),
        };
    }
    res.map_err(|e| match e {
        kube::Error::Api(s) if s.code == 403 => anyhow::anyhow!(
            "forbidden to reach {svc} through the API server (needs `get services/proxy`): {}",
            s.message
        ),
        kube::Error::Api(s) if s.code == 503 => {
            anyhow::anyhow!("the API server cannot reach {svc}: {}", s.message)
        }
        kube::Error::Api(s) => anyhow::anyhow!("{svc}: {} ({})", s.message, s.code),
        other => anyhow::anyhow!("{svc}: {other}"),
    })
}

fn prom_data(text: &str) -> Result<Value> {
    let v: Value = serde_json::from_str(text).with_context(|| {
        format!(
            "not a Prometheus answer: {}",
            text.chars().take(200).collect::<String>()
        )
    })?;
    if v["status"] != "success" {
        bail!("{}", v["error"].as_str().unwrap_or("query failed"));
    }
    Ok(v["data"].clone())
}

#[derive(Serialize, Clone, Debug)]
pub struct Series {
    pub labels: serde_json::Map<String, Value>,
    /// [unix seconds, value]
    pub points: Vec<(f64, f64)>,
}

fn series(data: &Value) -> Vec<Series> {
    let to_f =
        |p: &Value| -> Option<(f64, f64)> { Some((p[0].as_f64()?, p[1].as_str()?.parse().ok()?)) };
    data["result"]
        .as_array()
        .map(|rs| {
            rs.iter()
                .map(|r| Series {
                    labels: r["metric"].as_object().cloned().unwrap_or_default(),
                    points: match r["values"].as_array() {
                        Some(vs) => vs.iter().filter_map(to_f).collect(),
                        None => to_f(&r["value"]).into_iter().collect(),
                    },
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A step giving about 120 points over `range` seconds.
pub fn step_for(range: i64) -> i64 {
    (range / 120).max(15)
}

pub async fn range(
    client: &kube::Client,
    ep: &Endpoint,
    q: &str,
    range: i64,
    step: Option<i64>,
) -> Result<Vec<Series>> {
    let end = crate::kube::now();
    let step = step.unwrap_or_else(|| step_for(range));
    let qs = query_string(&[
        ("query", q.to_string()),
        ("start", (end - range).to_string()),
        ("end", end.to_string()),
        ("step", step.to_string()),
    ]);
    let text = get(client, ep, &format!("/api/v1/query_range?{qs}")).await?;
    Ok(series(&prom_data(&text)?))
}

pub async fn instant(client: &kube::Client, ep: &Endpoint, q: &str) -> Result<Vec<Series>> {
    let text = get(
        client,
        ep,
        &format!(
            "/api/v1/query?{}",
            query_string(&[("query", q.to_string())])
        ),
    )
    .await?;
    Ok(series(&prom_data(&text)?))
}

/// Pod names a workload's pods have: `api-7d9f8b6c5-x2k4p` for a Deployment, `db-0` for a
/// StatefulSet. Close enough to keep `api` from matching `api-worker`'s pods.
pub fn pod_regex(kind: &str, name: &str) -> String {
    let n = regex_escape(name);
    match kind {
        "Deployment" => format!("{n}-[a-z0-9]{{6,10}}-[a-z0-9]{{5}}"),
        "StatefulSet" => format!("{n}-[0-9]+"),
        "DaemonSet" => format!("{n}-[a-z0-9]{{5}}"),
        "CronJob" => format!("{n}-[0-9]+-[a-z0-9]{{5}}"),
        "Job" => format!("{n}-[a-z0-9]{{5}}"),
        _ => format!("{n}-.*"),
    }
}

fn regex_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if ".+*?()[]{}|^$\\".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}

fn label_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

pub struct Selector {
    pub namespace: String,
    pub pod_re: String,
}

impl Selector {
    pub fn labels(&self) -> String {
        format!(
            r#"namespace="{}",pod=~"{}""#,
            label_escape(&self.namespace),
            label_escape(&self.pod_re)
        )
    }
}

/// CPU and memory of a workload's pods (summed), and the metrics its pods expose themselves.
pub async fn workload(
    client: &kube::Client,
    ep: &Endpoint,
    sel: &Selector,
    range_s: i64,
) -> Result<Value> {
    let l = sel.labels();
    let cpu = format!(
        r#"sum(rate(container_cpu_usage_seconds_total{{{l},container!="",container!="POD"}}[5m]))"#
    );
    let mem =
        format!(r#"sum(container_memory_working_set_bytes{{{l},container!="",container!="POD"}})"#);
    let cpu_by_pod = format!(
        r#"sum by (pod) (rate(container_cpu_usage_seconds_total{{{l},container!="",container!="POD"}}[5m]))"#
    );
    let mem_by_pod = format!(
        r#"sum by (pod) (container_memory_working_set_bytes{{{l},container!="",container!="POD"}})"#
    );
    let restarts =
        format!(r#"sum(increase(kube_pod_container_status_restarts_total{{{l}}}[10m]))"#);
    let names = format!(r#"group by (__name__) ({{{l}}})"#);
    let (cpu, mem, cpu_pod, mem_pod, restarts, names) = tokio::join!(
        range(client, ep, &cpu, range_s, None),
        range(client, ep, &mem, range_s, None),
        instant(client, ep, &cpu_by_pod),
        instant(client, ep, &mem_by_pod),
        range(client, ep, &restarts, range_s, None),
        instant(client, ep, &names),
    );
    let first = |r: Result<Vec<Series>>| -> Value {
        match r {
            Ok(mut s) if !s.is_empty() => json!(s.swap_remove(0).points),
            Ok(_) => json!([]),
            Err(e) => json!({ "error": e.to_string() }),
        }
    };
    let per_pod = |r: Result<Vec<Series>>| -> Value {
        r.map(|s| {
            s.into_iter()
                .map(|x| json!({ "pod": x.labels.get("pod"), "value": x.points.first().map(|p| p.1) }))
                .collect::<Vec<_>>()
        })
        .map(Value::from)
        .unwrap_or_else(|e| json!({ "error": e.to_string() }))
    };
    let mut own: Vec<String> = names
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            s.labels
                .get("__name__")
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .filter(|n| !is_platform_metric(n))
        .collect();
    let histograms: Vec<String> = own
        .iter()
        .filter_map(|n| n.strip_suffix("_bucket").map(String::from))
        .collect();
    own.retain(|n| {
        !n.strip_suffix("_sum")
            .is_some_and(|b| histograms.iter().any(|h| h == b))
    });
    own.sort_by_key(|n| (is_runtime_metric(n), n.clone()));
    let own: Vec<Value> = own
        .into_iter()
        .map(|n| json!({ "name": n, "query": suggested_query(&n, &l), "runtime": is_runtime_metric(&n) }))
        .collect();
    Ok(json!({
        "selector": l,
        "cpu": first(cpu),
        "memory": first(mem),
        "restarts": first(restarts),
        "cpu_by_pod": per_pod(cpu_pod),
        "memory_by_pod": per_pod(mem_pod),
        "own_metrics": own,
    }))
}

/// Metrics every pod has (cAdvisor, kube-state-metrics, scrape bookkeeping): not the app's own.
fn is_platform_metric(n: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "container_",
        "kube_",
        "kubelet_",
        "machine_",
        "node_",
        "scrape_",
        "prober_",
        "storage_operation",
        "ALERTS",
    ];
    PREFIXES.iter().any(|p| n.starts_with(p))
        || n == "up"
        || n.contains(':')
        || n.ends_with("_created")
}

/// The language runtime's own (Go, JVM, Node…): shown after the app's.
fn is_runtime_metric(n: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "go_",
        "process_",
        "promhttp_",
        "jvm_",
        "nodejs_",
        "python_",
        "dotnet_",
        "ruby_",
        "erlang_",
        "tokio_",
    ];
    PREFIXES.iter().any(|p| n.starts_with(p))
}

/// A sensible chart for a metric, by its name's convention: a rate for counters, p95 for
/// histograms, the sum for gauges.
pub fn suggested_query(name: &str, labels: &str) -> String {
    if let Some(base) = name.strip_suffix("_bucket") {
        format!("histogram_quantile(0.95, sum by (le) (rate({base}_bucket{{{labels}}}[5m])))")
    } else if name.ends_with("_total") || name.ends_with("_count") || name.ends_with("_sum") {
        format!("sum(rate({name}{{{labels}}}[5m]))")
    } else {
        format!("sum({name}{{{labels}}})")
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct LogLine {
    /// unix nanoseconds
    pub ts: i64,
    pub line: String,
    pub labels: serde_json::Map<String, Value>,
}

/// LogQL (Loki) or LogsQL (VictoriaLogs), newest first.
/// `before`: only lines older than this (unix nanoseconds), to page back through history.
pub async fn logs(
    client: &kube::Client,
    ep: &Endpoint,
    q: &str,
    range_s: i64,
    limit: usize,
    before: Option<i128>,
) -> Result<Vec<LogLine>> {
    let end_ns = before.map_or(crate::kube::now() as i128 * 1_000_000_000, |b| b - 1);
    let end = (end_ns / 1_000_000_000) as i64;
    let start = end - range_s;
    if ep.kind == "victorialogs" {
        let qs = query_string(&[
            ("query", q.to_string()),
            ("start", start.to_string()),
            (
                "end",
                format!("{}.{:09}", end_ns / 1_000_000_000, end_ns % 1_000_000_000),
            ),
            ("limit", limit.to_string()),
        ]);
        let text = get(client, ep, &format!("/select/logsql/query?{qs}")).await?;
        let mut out: Vec<LogLine> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .map(|v| {
                let mut labels = v.as_object().cloned().unwrap_or_default();
                let line = labels
                    .remove("_msg")
                    .and_then(|m| m.as_str().map(crate::workloads::strip_ansi))
                    .unwrap_or_default();
                let ts = labels
                    .remove("_time")
                    .and_then(|t| {
                        t.as_str()
                            .and_then(|t| t.parse::<k8s_openapi::jiff::Timestamp>().ok())
                    })
                    .map_or(0, |t| t.as_nanosecond() as i64);
                labels.remove("_stream");
                labels.remove("_stream_id");
                LogLine { ts, line, labels }
            })
            .collect();
        out.sort_by_key(|l| std::cmp::Reverse(l.ts));
        return Ok(out);
    }
    let qs = query_string(&[
        ("query", q.to_string()),
        ("start", format!("{}", start as i128 * 1_000_000_000)),
        ("end", end_ns.to_string()),
        ("limit", limit.to_string()),
        ("direction", "backward".into()),
    ]);
    let text = get(client, ep, &format!("/loki/api/v1/query_range?{qs}")).await?;
    let data = prom_data(&text)?;
    let mut out = vec![];
    for stream in data["result"].as_array().into_iter().flatten() {
        let mut labels = stream["stream"].as_object().cloned().unwrap_or_default();
        // `pod` and `namespace` whatever Loki calls them, for the CLI and the panel.
        let (ns, pod) = ep.log_labels();
        for (from, to) in [(ns, "namespace"), (pod, "pod")] {
            if let Some(v) = labels.get(from).cloned() {
                labels.entry(to).or_insert(v);
            }
        }
        for v in stream["values"].as_array().into_iter().flatten() {
            out.push(LogLine {
                ts: v[0].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                line: crate::workloads::strip_ansi(v[1].as_str().unwrap_or_default()),
                labels: labels.clone(),
            });
        }
    }
    out.sort_by_key(|l| std::cmp::Reverse(l.ts));
    out.truncate(limit);
    Ok(out)
}

/// The query for a workload's logs in the backend's language.
pub fn workload_log_query(ep: &Endpoint, sel: &Selector, grep: Option<&str>) -> String {
    let filter = grep.filter(|g| !g.is_empty());
    if ep.kind == "victorialogs" {
        let base = format!(
            r#"kubernetes.pod_namespace:="{}" kubernetes.pod_name:~"{}""#,
            label_escape(&sel.namespace),
            label_escape(&sel.pod_re)
        );
        return match filter {
            Some(g) => format!(r#"{base} "{}""#, label_escape(g)),
            None => base,
        };
    }
    let (ns, pod) = ep.log_labels();
    let base = format!(
        r#"{{{ns}="{}",{pod}=~"{}"}}"#,
        label_escape(&sel.namespace),
        label_escape(&sel.pod_re)
    );
    match filter {
        Some(g) => format!(r#"{base} |~ "(?i){}""#, label_escape(g)),
        None => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_paths() {
        assert_eq!(
            proxy_path("monitoring/prometheus-operated:9090", false).unwrap(),
            "/api/v1/namespaces/monitoring/services/prometheus-operated:9090/proxy"
        );
        assert_eq!(
            proxy_path("logging/loki-gateway:80", true).unwrap(),
            "/api/v1/namespaces/logging/services/https:loki-gateway:80/proxy"
        );
    }

    #[test]
    fn log_queries_use_lokis_labels() {
        let sel = Selector {
            namespace: "api".into(),
            pod_re: "api-.*".into(),
        };
        let mut ep = Endpoint {
            kind: "loki".into(),
            ..Default::default()
        };
        assert_eq!(
            workload_log_query(&ep, &sel, None),
            r#"{namespace="api",pod=~"api-.*"}"#
        );
        ep.labels = Some(["k8s_namespace_name".into(), "k8s_pod_name".into()]);
        assert_eq!(
            workload_log_query(&ep, &sel, Some("err")),
            r#"{k8s_namespace_name="api",k8s_pod_name=~"api-.*"} |~ "(?i)err""#
        );
    }

    #[test]
    fn workload_pods() {
        assert_eq!(
            pod_regex("Deployment", "api"),
            "api-[a-z0-9]{6,10}-[a-z0-9]{5}"
        );
        assert_eq!(pod_regex("StatefulSet", "db.x"), "db\\.x-[0-9]+");
    }

    #[test]
    fn queries_by_convention() {
        assert_eq!(
            suggested_query("http_requests_total", "a=\"b\""),
            "sum(rate(http_requests_total{a=\"b\"}[5m]))"
        );
        assert!(
            suggested_query("http_duration_seconds_bucket", "x")
                .starts_with("histogram_quantile(0.95")
        );
        assert_eq!(suggested_query("queue_depth", "x"), "sum(queue_depth{x})");
        assert!(is_platform_metric("container_cpu_usage_seconds_total"));
        assert!(!is_platform_metric("http_requests_total"));
        assert!(!is_platform_metric("uptime_seconds"));
        assert!(is_platform_metric(
            "namespace_workload_pod:kube_pod_owner:relabel"
        ));
        assert!(is_runtime_metric("go_goroutines"));
    }

    #[test]
    fn parses_prometheus_series() {
        let v: Value = serde_json::from_str(
            r#"{"status":"success","data":{"resultType":"matrix","result":[{"metric":{"pod":"a"},"values":[[1,"0.5"],[2,"1"]]}]}}"#,
        )
        .unwrap();
        let s = series(&v["data"]);
        assert_eq!(s[0].points, vec![(1.0, 0.5), (2.0, 1.0)]);
    }
}
