//! The cluster's Grafana dashboards. With Grafana connected (`vigie grafana-connect`), all of
//! Grafana's, run by Grafana (see grafana.rs). Otherwise read where they're provisioned from:
//! ConfigMaps labelled `grafana_dashboard` (kube-prometheus-stack, Grafana's sidecar) and
//! grafana-operator's GrafanaDashboard resources, their PromQL run against the cluster's metrics
//! backend. Either way the variables are filled from what you're looking at.

use crate::config::{Cluster, Endpoint};
use crate::obs;
use anyhow::{Context, Result};
use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::{Api, ApiResource, DynamicObject, GroupVersionKind, ListParams};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Serialize, Clone, Debug)]
pub struct Dashboard {
    /// `configmap/<ns>/<name>/<key>` or `grafanadashboard/<ns>/<name>`
    pub id: String,
    pub uid: Option<String>,
    pub title: String,
    pub tags: Vec<String>,
    pub vars: Vec<Var>,
    /// What it's about, from its variables: workload, pod, namespace or cluster.
    pub scope: &'static str,
    pub panels: Vec<Panel>,
    /// `grafana` (read from Grafana's API, run by Grafana) or `cluster`.
    pub source: &'static str,
    /// Grafana's variables as written, for resolving a `$datasource`.
    #[serde(skip)]
    pub templating: Value,
}

#[derive(Serialize, Clone, Debug)]
pub struct Var {
    pub name: String,
    pub current: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Panel {
    pub title: String,
    pub kind: String,
    pub unit: Option<String>,
    pub queries: Vec<Query>,
    #[serde(skip)]
    pub datasource: Value,
    /// A text panel's Markdown or HTML (`mode`): nothing to run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Query {
    pub expr: String,
    pub legend: Option<String>,
    /// What a table panel calls this query's column (its `Value #A` override).
    pub column: Option<String>,
    /// The query as Grafana has it, to send back to Grafana.
    #[serde(skip)]
    pub target: Value,
}

fn s(v: &Value) -> Option<String> {
    v.as_str().map(String::from).filter(|x| !x.is_empty())
}

/// Panels with queries; `every`: whatever their datasource (Grafana runs them), else PromQL only.
fn panels(list: &Value, out: &mut Vec<Panel>, every: bool) {
    for p in list.as_array().into_iter().flatten() {
        if p["type"] == "row" {
            panels(&p["panels"], out, every);
            continue;
        }
        if p["type"] == "text" {
            if let Some(content) = s(&p["options"]["content"]).or_else(|| s(&p["content"])) {
                out.push(Panel {
                    title: s(&p["title"]).unwrap_or_default(),
                    kind: "text".into(),
                    unit: None,
                    queries: vec![],
                    datasource: Value::Null,
                    content: Some(content),
                    mode: s(&p["options"]["mode"]).or_else(|| s(&p["mode"])),
                });
            }
            continue;
        }
        let loki = |t: &Value| {
            t["datasource"]["type"] == "loki"
                || p["datasource"]["type"] == "loki"
                || t["expr"]
                    .as_str()
                    .is_some_and(|e| e.trim_start().starts_with('{'))
        };
        let grafana_itself = |t: &Value| {
            let ds = if t["datasource"].is_null() {
                &p["datasource"]
            } else {
                &t["datasource"]
            };
            ["grafana", "datasource", "-- Grafana --", "-- Dashboard --"]
                .iter()
                .any(|x| ds["type"] == *x || ds["uid"] == *x || ds == *x)
        };
        // Table columns are named by an override or a rename transformation of `Value #<refId>`.
        let column = |ref_id: &str| -> Option<String> {
            let want = format!("Value #{ref_id}");
            let by_override = p["fieldConfig"]["overrides"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|o| o["matcher"]["options"] == want.as_str())
                .and_then(|o| {
                    o["properties"]
                        .as_array()?
                        .iter()
                        .find(|x| x["id"] == "displayName")
                        .and_then(|x| s(&x["value"]))
                });
            by_override.or_else(|| {
                p["transformations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find_map(|t| s(&t["options"]["renameByName"][&want]))
            })
        };
        let queries: Vec<Query> = p["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, t)| t["hide"] != true && if every { !grafana_itself(t) } else { !loki(t) })
            .filter_map(|(i, t)| {
                let ref_id =
                    s(&t["refId"]).unwrap_or_else(|| ((b'A' + (i as u8 % 26)) as char).to_string());
                let expr = if every {
                    ["expr", "rawSql", "query", "sql", "rawQuery", "queryText"]
                        .iter()
                        .find_map(|f| s(&t[*f]))
                        .unwrap_or_default()
                } else {
                    s(&t["expr"])?
                };
                let mut target = t.clone();
                target["refId"] = json!(ref_id);
                Some(Query {
                    expr,
                    legend: s(&t["legendFormat"]),
                    column: column(&ref_id),
                    target,
                })
            })
            .collect();
        if queries.is_empty() {
            // Not drawn here, but said: a dashboard shouldn't look shorter than in Grafana.
            let targets = p["targets"].as_array().map_or(&[][..], Vec::as_slice);
            let note = if !every && !targets.is_empty() && targets.iter().all(loki) {
                "*A Loki query: drawn once Grafana is connected (`vigie grafana-connect`).*".into()
            } else {
                format!(
                    "*A `{}` panel: shown in Grafana only.*",
                    s(&p["type"]).unwrap_or_else(|| "custom".into())
                )
            };
            out.push(Panel {
                title: s(&p["title"]).unwrap_or_default(),
                kind: "text".into(),
                unit: None,
                queries: vec![],
                datasource: Value::Null,
                content: Some(note),
                mode: None,
            });
            continue;
        }
        out.push(Panel {
            title: s(&p["title"]).unwrap_or_default(),
            kind: s(&p["type"]).unwrap_or_else(|| "timeseries".into()),
            unit: s(&p["fieldConfig"]["defaults"]["unit"]).or_else(|| s(&p["yaxes"][0]["format"])),
            queries,
            datasource: p["datasource"].clone(),
            content: None,
            mode: None,
        });
    }
}

const WORKLOAD_VARS: &[&str] = &[
    "workload",
    "deployment",
    "statefulset",
    "daemonset",
    "job",
    "app",
    "service",
    "container",
];

pub fn parse(d: &Value, id: String) -> Option<Dashboard> {
    parse_with(d, id, false)
}

/// A dashboard read from Grafana's API: every panel kept, whatever its datasource.
pub fn parse_grafana(d: &Value, id: String) -> Option<Dashboard> {
    parse_with(d, id, true)
}

fn parse_with(d: &Value, id: String, grafana: bool) -> Option<Dashboard> {
    let title = s(&d["title"])?;
    let mut list = vec![];
    panels(&d["panels"], &mut list, grafana);
    for row in d["rows"].as_array().into_iter().flatten() {
        panels(&row["panels"], &mut list, grafana);
    }
    let vars: Vec<Var> = d["templating"]["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| {
            !matches!(
                t["type"].as_str(),
                Some("datasource" | "constant" | "adhoc")
            )
        })
        .filter_map(|t| {
            let current = &t["current"]["value"];
            Some(Var {
                name: s(&t["name"])?,
                current: s(current).or_else(|| current.get(0).and_then(s)),
            })
        })
        .collect();
    let has = |n: &str| vars.iter().any(|v| v.name == n);
    let scope = if has("namespace") && WORKLOAD_VARS.iter().any(|w| has(w)) {
        "workload"
    } else if has("pod") {
        "pod"
    } else if has("namespace") {
        "namespace"
    } else {
        "cluster"
    };
    Some(Dashboard {
        id,
        uid: s(&d["uid"]),
        title,
        tags: d["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(s)
            .collect(),
        vars,
        scope,
        panels: list,
        source: if grafana { "grafana" } else { "cluster" },
        templating: d["templating"]["list"].clone(),
    })
}

pub async fn list(client: &kube::Client) -> Result<Vec<Dashboard>> {
    let lp = ListParams::default().labels("grafana_dashboard");
    let cms = Api::<ConfigMap>::all(client.clone())
        .list(&lp)
        .await
        .map_err(crate::kube::explain)?;
    let mut out = vec![];
    for cm in cms.items {
        let (ns, name) = (
            cm.metadata.namespace.unwrap_or_default(),
            cm.metadata.name.unwrap_or_default(),
        );
        for (key, text) in cm.data.unwrap_or_default() {
            if let Ok(v) = serde_json::from_str::<Value>(&text)
                && let Some(d) = parse(&v, format!("configmap/{ns}/{name}/{key}"))
            {
                out.push(d);
            }
        }
    }
    let ar = ApiResource::from_gvk(&GroupVersionKind::gvk(
        "grafana.integreatly.org",
        "v1beta1",
        "GrafanaDashboard",
    ));
    if let Ok(list) = Api::<DynamicObject>::all_with(client.clone(), &ar)
        .list(&ListParams::default())
        .await
    {
        for o in list.items {
            let id = format!(
                "grafanadashboard/{}/{}",
                o.metadata.namespace.clone().unwrap_or_default(),
                o.metadata.name.clone().unwrap_or_default()
            );
            if let Some(v) = o.data["spec"]["json"]
                .as_str()
                .and_then(|t| serde_json::from_str::<Value>(t).ok())
                && let Some(d) = parse(&v, id)
            {
                out.push(d);
            }
        }
    }
    out.sort_by(|a, b| a.title.cmp(&b.title));
    Ok(out)
}

/// A dashboard by id, uid or title (case-insensitive, or the one title containing it).
pub fn find<'a>(all: &'a [Dashboard], wanted: &str) -> Result<&'a Dashboard> {
    let w = wanted.to_lowercase();
    if let Some(d) = all
        .iter()
        .find(|d| d.id == wanted || d.uid.as_deref() == Some(wanted) || d.title.to_lowercase() == w)
    {
        return Ok(d);
    }
    let hits: Vec<_> = all
        .iter()
        .filter(|d| d.title.to_lowercase().contains(&w))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => anyhow::bail!("no dashboard matches {wanted:?} (`vigie dashboards` lists them)"),
        many => anyhow::bail!(
            "{wanted:?} matches several dashboards: {}",
            many.iter()
                .map(|d| d.title.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// What a dashboard's variables become, for a workload (`kind`, `name`) in `namespace`, or a namespace.
pub fn context(namespace: Option<&str>, workload: Option<(&str, &str)>) -> HashMap<String, Value> {
    let mut v = HashMap::new();
    v.insert("cluster".into(), json!(""));
    if let Some(ns) = namespace {
        v.insert("namespace".into(), json!(ns));
    }
    if let Some((kind, name)) = workload {
        let lower = kind.to_lowercase();
        v.insert("workload".into(), json!(name));
        v.insert("type".into(), json!(lower));
        v.insert(lower, json!(name));
        v.insert("app".into(), json!(name));
        v.insert("service".into(), json!(name));
        v.insert("pod".into(), json!({ "regex": obs::pod_regex(kind, name) }));
    }
    v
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

/// Grafana's PromQL made runnable: its built-in intervals, and each variable from `vars` (a
/// string, or `{"regex": …}`), else the dashboard's current value, else anything (`.*`). A
/// variable in an exact match (`pod="$pod"`) becomes a regex match when its value is one.
pub fn expand(
    expr: &str,
    d: &Dashboard,
    vars: &HashMap<String, Value>,
    range: i64,
    step: i64,
) -> String {
    let rate = format!("{}s", (step * 4).max(60));
    let mut e = expr
        .replace("$__rate_interval", &rate)
        .replace("${__rate_interval}", &rate)
        .replace("$__interval_ms", &(step * 1000).to_string())
        .replace("$__interval", &format!("{step}s"))
        .replace("${__interval}", &format!("{step}s"))
        .replace("$__range_s", &range.to_string())
        .replace("$__range", &format!("{range}s"))
        .replace("$interval", &rate)
        .replace("$resolution", &format!("{step}s"));
    let value = |name: &str| -> (String, bool) {
        match vars.get(name) {
            Some(Value::String(s)) => (s.clone(), false),
            Some(v) if v["regex"].is_string() => (v["regex"].as_str().unwrap().to_string(), true),
            _ => match d
                .vars
                .iter()
                .find(|v| v.name == name)
                .and_then(|v| v.current.clone())
            {
                Some(c) if c != "$__all" && c != "All" => (c, false),
                _ => (".*".into(), true),
            },
        }
    };
    let mut names: Vec<&str> = d.vars.iter().map(|v| v.name.as_str()).collect();
    for k in vars.keys() {
        if !names.contains(&k.as_str()) {
            names.push(k);
        }
    }
    let mut rest = e.as_str();
    let mut undeclared = vec![];
    while let Some(at) = rest.find('$') {
        rest = &rest[at + 1..];
        let name: String = rest
            .trim_start_matches('{')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() && !name.starts_with("__") && !names.contains(&name.as_str()) {
            undeclared.push(name);
        }
    }
    names.extend(undeclared.iter().map(String::as_str));
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    names.dedup();
    for name in names {
        let (val, is_re) = value(name);
        for form in [
            format!("${{{name}}}"),
            format!("${{{name}:regex}}"),
            format!("[[{name}]]"),
            format!("${name}"),
        ] {
            if !e.contains(&form) {
                continue;
            }
            // PromQL quotes with " or '.
            for q in ['"', '\''] {
                if is_re {
                    e = e.replace(&format!("!={q}{form}{q}"), &format!("!~{q}{val}{q}"));
                    e = e.replace(&format!("={q}{form}{q}"), &format!("=~{q}{val}{q}"));
                    e = e.replace(&format!("=~{q}{form}{q}"), &format!("=~{q}{val}{q}"));
                } else {
                    e = e.replace(
                        &format!("=~{q}{form}{q}"),
                        &format!("=~{q}{}{q}", regex_escape(&val)),
                    );
                }
            }
            e = e.replace(&form, &val);
        }
    }
    e
}

pub fn legend(format: Option<&str>, labels: &serde_json::Map<String, Value>) -> String {
    match format {
        Some(f) if f != "__auto" => {
            let mut out = f.to_string();
            for (k, v) in labels {
                out = out.replace(&format!("{{{{{k}}}}}"), v.as_str().unwrap_or(""));
                out = out.replace(&format!("{{{{ {k} }}}}"), v.as_str().unwrap_or(""));
            }
            out
        }
        _ => labels
            .iter()
            .filter(|(k, _)| *k != "__name__")
            .map(|(_, v)| v.as_str().unwrap_or("").to_string())
            .collect::<Vec<_>>()
            .join(" · "),
    }
}

const MAX_SERIES: usize = 8;

/// Every panel's queries run, its series named by the legend format.
/// One panel's queries run, its series named by their legend format.
async fn panel(
    client: &kube::Client,
    ep: &Endpoint,
    d: &Dashboard,
    index: usize,
    vars: &HashMap<String, Value>,
    range: i64,
    step: i64,
) -> Value {
    let Some(p) = d.panels.get(index) else {
        return json!({ "index": index, "error": "no such panel" });
    };
    if let Some(text) = text_panel(index, p) {
        return text;
    }
    let jobs = p.queries.iter().map(|q| async move {
        let expr = expand(&q.expr, d, vars, range, step);
        (
            q,
            obs::range(client, ep, &expr, range, Some(step)).await,
            expr,
        )
    });
    let mut series = vec![];
    let mut errors = vec![];
    let mut exprs = vec![];
    for (q, r, expr) in futures::future::join_all(jobs).await {
        match r {
            Ok(list) => series.extend(list.into_iter().map(|s| {
                let name = legend(q.legend.as_deref(), &s.labels);
                let name = match &q.column {
                    Some(c) if p.queries.len() > 1 => format!("{c} · {name}"),
                    _ => name,
                };
                json!({ "name": name, "points": s.points })
            })),
            Err(e) => errors.push(e.to_string()),
        }
        exprs.push(expr);
    }
    let total = series.len();
    series.truncate(MAX_SERIES);
    json!({
        "index": index, "title": p.title, "kind": p.kind, "unit": p.unit, "queries": exprs,
        "series": series, "more": total.saturating_sub(MAX_SERIES),
        "error": if series.is_empty() { errors.first().cloned() } else { None },
    })
}

/// A text panel as it is (nothing to run).
pub fn text_panel(index: usize, p: &Panel) -> Option<Value> {
    p.content.as_ref().map(|c| {
        json!({ "index": index, "title": p.title, "kind": "text", "content": c, "mode": p.mode, "series": [] })
    })
}

/// The dashboard's panels without running them: what to lay out before the data comes.
pub fn layout(d: &Dashboard) -> Value {
    let panels: Vec<Value> = d
        .panels
        .iter()
        .enumerate()
        .map(|(index, p)| json!({ "index": index, "title": p.title, "kind": p.kind, "unit": p.unit, "content": p.content, "mode": p.mode }))
        .collect();
    json!({ "id": d.id, "title": d.title, "scope": d.scope, "panels": panels })
}

/// These panels (all when `only` is None) with their data.
pub async fn render(
    client: &kube::Client,
    ep: &Endpoint,
    d: &Dashboard,
    vars: &HashMap<String, Value>,
    range: i64,
    only: Option<&[usize]>,
) -> Value {
    let step = obs::step_for(range);
    let indices: Vec<usize> = match only {
        Some(list) => list.to_vec(),
        None => (0..d.panels.len()).collect(),
    };
    let panels = futures::future::join_all(
        indices
            .into_iter()
            .map(|i| panel(client, ep, d, i, vars, range, step)),
    )
    .await;
    json!({ "id": d.id, "title": d.title, "scope": d.scope, "range": range, "panels": panels })
}

/// The dashboards worth showing for a workload: about a workload or a pod first.
pub fn for_workload(all: &[Dashboard]) -> Vec<&Dashboard> {
    let mut out: Vec<&Dashboard> = all
        .iter()
        .filter(|d| matches!(d.scope, "workload" | "pod"))
        .collect();
    out.sort_by_key(|d| (d.scope != "workload", d.title.clone()));
    out
}

pub fn summary(d: &Dashboard) -> Value {
    json!({
        "id": d.id, "uid": d.uid, "title": d.title, "tags": d.tags, "scope": d.scope, "source": d.source,
        "vars": d.vars.iter().map(|v| v.name.clone()).collect::<Vec<_>>(), "panels": d.panels.len(),
    })
}

/// Grafana's dashboards when it's connected (`vigie grafana-connect`), else the cluster's.
pub async fn list_for(client: &kube::Client, name: &str, c: &Cluster) -> Result<Vec<Dashboard>> {
    match (&c.grafana, crate::grafana::token(name)) {
        (Some(ep), Some(token)) => crate::grafana::dashboards(client, ep, &token)
            .await
            .context("reading Grafana's dashboards (`vigie grafana-connect` makes a new token)"),
        _ => list(client).await,
    }
}

pub async fn load(
    client: &kube::Client,
    name: &str,
    c: &Cluster,
    wanted: &str,
) -> Result<Dashboard> {
    let all = list_for(client, name, c).await?;
    find(&all, wanted).cloned().context("dashboard")
}

/// These panels with their data: run by Grafana when the dashboard comes from it, else as PromQL
/// against the cluster's metrics backend.
pub async fn render_for(
    client: &kube::Client,
    name: &str,
    c: &Cluster,
    d: &Dashboard,
    vars: &HashMap<String, Value>,
    range: i64,
    only: Option<&[usize]>,
) -> Result<Value> {
    if d.source == "grafana" {
        let ep = c
            .grafana
            .as_ref()
            .context("Grafana isn't connected to this cluster any more")?;
        let token = crate::grafana::token(name)
            .context("no Grafana token: `vigie grafana-connect` makes one")?;
        return Ok(crate::grafana::render(client, ep, &token, d, vars, range, only).await);
    }
    let ep = c
        .metrics
        .as_ref()
        .context("no metrics backend found in this cluster")?;
    Ok(render(client, ep, d, vars, range, only).await)
}

type Parsed = (std::time::Instant, std::sync::Arc<Vec<Dashboard>>);

/// The cluster's dashboards, parsed at most once a minute.
#[derive(Default)]
pub struct Cache(tokio::sync::Mutex<HashMap<String, Parsed>>);

impl Cache {
    pub async fn get(
        &self,
        cluster: &str,
        c: &Cluster,
        client: &kube::Client,
        fresh: bool,
    ) -> Result<std::sync::Arc<Vec<Dashboard>>> {
        let mut m = self.0.lock().await;
        if !fresh
            && let Some((at, all)) = m.get(cluster)
            && at.elapsed() < std::time::Duration::from_secs(60)
        {
            return Ok(all.clone());
        }
        let all = std::sync::Arc::new(list_for(client, cluster, c).await?);
        m.insert(
            cluster.to_string(),
            (std::time::Instant::now(), all.clone()),
        );
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload_dashboard() -> Dashboard {
        parse(
            &json!({
                "title": "Kubernetes / Compute Resources / Workload", "uid": "abc",
                "templating": { "list": [
                    { "name": "datasource", "type": "datasource" },
                    { "name": "cluster", "type": "query" },
                    { "name": "namespace", "type": "query" },
                    { "name": "type", "type": "query" },
                    { "name": "workload", "type": "query" },
                    { "name": "quantile", "type": "custom", "current": { "value": "0.99" } }
                ] },
                "panels": [
                    { "type": "row", "panels": [
                        { "type": "timeseries", "title": "CPU", "targets": [{ "expr": "sum(rate(x{cluster=\"$cluster\", namespace=\"$namespace\", workload=\"$workload\", workload_type=~\"$type\"}[$__rate_interval]))", "legendFormat": "{{pod}}" }] }
                    ] },
                    { "type": "timeseries", "title": "Memory", "fieldConfig": { "defaults": { "unit": "bytes" } },
                      "targets": [{ "expr": "sum(m{namespace=\"$namespace\", pod=\"$pod\"})" }] },
                    { "type": "text", "title": "Notes" },
                    { "type": "logs", "title": "Logs", "datasource": { "type": "loki" }, "targets": [{ "expr": "{namespace=\"$namespace\"}" }] }
                ]
            }),
            "configmap/monitoring/x/w.json".into(),
        )
        .unwrap()
    }

    #[test]
    fn parses_panels_vars_and_scope() {
        let d = workload_dashboard();
        assert_eq!(d.scope, "workload");
        assert_eq!(
            d.panels.len(),
            3,
            "rows unfold; an empty text panel is left out; the Loki one is said, not drawn"
        );
        assert!(d.panels[2].content.as_deref().unwrap().contains("Loki"));
        assert_eq!(d.panels[1].unit.as_deref(), Some("bytes"));
        assert_eq!(
            d.vars.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(),
            ["cluster", "namespace", "type", "workload", "quantile"]
        );
    }

    #[test]
    fn expands_variables_for_a_workload() {
        let d = workload_dashboard();
        let vars = context(Some("payments"), Some(("Deployment", "payments-api")));
        let cpu = expand(&d.panels[0].queries[0].expr, &d, &vars, 3600, 30);
        assert_eq!(
            cpu,
            r#"sum(rate(x{cluster="", namespace="payments", workload="payments-api", workload_type=~"deployment"}[120s]))"#
        );
        let mem = expand(&d.panels[1].queries[0].expr, &d, &vars, 3600, 30);
        assert_eq!(
            mem,
            r#"sum(m{namespace="payments", pod=~"payments-api-[a-z0-9]{6,10}-[a-z0-9]{5}"})"#
        );
        let q = expand(
            "histogram_quantile($quantile, x{job=\"$job\"})",
            &d,
            &vars,
            3600,
            30,
        );
        assert_eq!(q, r#"histogram_quantile(0.99, x{job=~".*"})"#);
    }

    #[test]
    fn legends() {
        let mut labels = serde_json::Map::new();
        labels.insert("pod".into(), json!("api-1"));
        assert_eq!(legend(Some("{{pod}} cpu"), &labels), "api-1 cpu");
        assert_eq!(legend(None, &labels), "api-1");
    }
}
