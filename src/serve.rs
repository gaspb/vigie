//! `vigie serve`: the engine behind the herdr panel. 127.0.0.1 only, a random token on every
//! request, one per user, stops after an hour without requests.

use crate::config::{self, Cluster};
use crate::{alerts, argo, dashboards, deploy, discover, kube as k, obs, repo, why, workloads};
use anyhow::Result;
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use herdr_kit::engine::Info;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const IDLE: Duration = Duration::from_secs(3600);

fn lifecycle() -> herdr_kit::engine::Engine {
    herdr_kit::engine::Engine::new("vigie", VERSION)
}

pub fn stop() -> bool {
    lifecycle().stop()
}

/// Starts the engine in the background unless a current one runs; prints how to reach it.
pub fn ensure() -> Result<()> {
    println!("{}", lifecycle().ensure()?.to_json());
    Ok(())
}

struct Engine {
    info: Info,
    /// Clusters being discovered in the background: None while it runs, the error if it failed.
    discovering: Mutex<HashMap<String, Option<String>>>,
    /// What the last background discovery noted, per cluster.
    notes: Mutex<HashMap<String, Vec<String>>>,
    /// The last alerts check per repo folder: the panel and the status item share it.
    alerts: tokio::sync::Mutex<HashMap<String, (Instant, Value)>>,
    dashboards: dashboards::Cache,
    clients: tokio::sync::Mutex<HashMap<String, (String, kube::Client)>>,
    last: Mutex<Instant>,
    stop: tokio::sync::Notify,
}

type Shared = Arc<Engine>;

pub struct Fail(StatusCode, String);

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        let msg = format!("{e:#}");
        let code = if msg.starts_with("not found") || msg.starts_with("no cluster named") {
            StatusCode::NOT_FOUND
        } else if msg.starts_with("forbidden") {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::BAD_GATEWAY
        };
        Fail(code, msg)
    }
}

fn bad(msg: impl Into<String>) -> Fail {
    Fail(StatusCode::BAD_REQUEST, msg.into())
}

type R = Result<Json<Value>, Fail>;
type Q = Query<HashMap<String, String>>;

impl Engine {
    async fn cluster(&self, name: &str) -> Result<(Cluster, kube::Client), Fail> {
        let cfg = config::load()?;
        let (_, c) = cfg.pick(Some(name))?;
        let key = format!(
            "{}\u{1}{}",
            c.context,
            c.kubeconfig.clone().unwrap_or_default()
        );
        let mut clients = self.clients.lock().await;
        if let Some((k, client)) = clients.get(name)
            && *k == key
        {
            return Ok((c, client.clone()));
        }
        let client = k::client(&c).await?;
        clients.insert(name.to_string(), (key, client.clone()));
        Ok((c, client))
    }
}

fn guard(name: &str, c: &Cluster, confirm: Option<&str>) -> Result<(), Fail> {
    if c.prod() && confirm != Some(name) {
        return Err(Fail(
            StatusCode::FORBIDDEN,
            format!("{name} is prod: type its name to confirm"),
        ));
    }
    Ok(())
}

fn here(q: &HashMap<String, String>) -> Option<repo::Repo> {
    q.get("cwd")
        .filter(|c| !c.is_empty())
        .map(|c| repo::at(std::path::Path::new(c)))
}

fn range_of(q: &HashMap<String, String>, default: i64) -> Result<i64, Fail> {
    q.get("range")
        .map(|r| k::parse_duration(r))
        .transpose()
        .map_err(|e| bad(e.to_string()))
        .map(|r| r.unwrap_or(default))
}

async fn health() -> Json<Value> {
    Json(lifecycle().health())
}

async fn shutdown(State(e): State<Shared>) -> Json<Value> {
    e.stop.notify_one();
    Json(json!({ "ok": true }))
}

pub fn cluster_row(name: &str, c: &Cluster) -> Value {
    json!({
        "name": name, "context": c.context, "stage": c.stage, "note": c.note,
        "argocd": c.argocd.as_ref().map(|a| &a.namespaces),
        "metrics": c.metrics.as_ref().map(|m| m.describe()),
        "logs": c.logs.as_ref().map(|m| m.describe()),
        "grafana": c.grafana.as_ref().map(|m| m.describe()),
        "grafana_connected": c.grafana.is_some() && crate::grafana::token(name).is_some(),
        "discovered": c.discovered,
        "safe": c.safe(), "prod": c.prod(),
    })
}

async fn clusters(State(e): State<Shared>, q: Q) -> R {
    let cfg = config::load()?;
    let repo = here(&q);
    let discovering = e.discovering.lock().unwrap().clone();
    let notes = e.notes.lock().unwrap().clone();
    let rows = cfg.clusters.iter().map(|(n, c)| {
        let mut row = cluster_row(n, c);
        match discovering.get(n) {
            Some(None) => row["discovering"] = json!(true),
            Some(Some(err)) => row["discovery_error"] = json!(err),
            None => {}
        }
        if let Some(n) = notes.get(n) {
            row["notes"] = json!(n);
        }
        row
    });
    Ok(Json(json!({
        "clusters": rows.collect::<Vec<_>>(),
        "default": cfg.default,
        "file": config::path(),
        "repo": repo.map(|r| json!({ "name": r.name, "remote": r.remote })),
        "update": crate::update::available(),
    })))
}

async fn contexts() -> R {
    let cfg = config::load()?;
    let list = k::contexts(None)?;
    Ok(Json(json!({
        "contexts": list.iter().map(|c| {
            let added = cfg.clusters.iter().find(|(_, x)| x.context == c.name).map(|(n, _)| n.clone());
            json!({ "name": c.name, "server": c.server, "current": c.current, "added": added, "stage": config::guess_stage(&c.name) })
        }).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct AddReq {
    name: String,
    context: Option<String>,
    stage: Option<String>,
}

/// Adds a cluster and discovers what it has (shared with `vigie add`).
/// The cluster a kubeconfig context makes, before discovery.
pub fn prepare(
    name: &str,
    context: Option<&str>,
    stage: Option<&str>,
    kubeconfig: Option<&str>,
) -> Result<Cluster> {
    let context = k::resolve_context(context.unwrap_or(name), kubeconfig)?;
    Ok(Cluster {
        stage: stage
            .map(String::from)
            .unwrap_or_else(|| config::guess_stage(&context).into()),
        context,
        kubeconfig: kubeconfig.map(String::from),
        ..Default::default()
    })
}

/// Discovers what the cluster has and saves it under `name` (shared with `vigie add` and `discover`).
pub async fn discover_into(
    name: &str,
    mut c: Cluster,
    progress: bool,
) -> Result<(Cluster, discover::Found)> {
    if progress {
        eprintln!("  connecting with context {}", c.context);
    }
    let client = k::client(&c).await?;
    let mut found = discover::discover_with(&client, progress).await?;
    apply(&mut c, &found);
    crate::grafana::auto_connect(name, &c, &client, &mut found.notes).await;
    let mut cfg = config::load()?;
    cfg.clusters.insert(name.to_string(), c.clone());
    config::save(&cfg)?;
    Ok((c, found))
}

pub async fn add(
    name: &str,
    context: Option<&str>,
    stage: Option<&str>,
    kubeconfig: Option<&str>,
) -> Result<(Cluster, discover::Found)> {
    use std::io::IsTerminal;
    discover_into(
        name,
        prepare(name, context, stage, kubeconfig)?,
        std::io::stderr().is_terminal(),
    )
    .await
}

pub fn apply(c: &mut Cluster, f: &discover::Found) {
    c.argocd = f.argocd.clone();
    // A URL was set by hand (`vigie discover --metrics-url`): it stays over what discovery finds.
    c.metrics = c
        .metrics
        .take()
        .filter(|m| m.url.is_some())
        .or_else(|| f.metrics.clone());
    c.logs = c
        .logs
        .take()
        .filter(|m| m.url.is_some())
        .or_else(|| f.logs.clone());
    c.grafana = c
        .grafana
        .take()
        .filter(|m| m.url.is_some())
        .or_else(|| f.grafana.clone());
    c.discovered = Some(k::now() as u64);
}

/// Saves the cluster at once and discovers in the background: `GET /clusters` says when it's done.
async fn add_cluster(State(e): State<Shared>, Json(r): Json<AddReq>) -> R {
    let c = prepare(&r.name, r.context.as_deref(), r.stage.as_deref(), None)?;
    let mut cfg = config::load()?;
    cfg.clusters.insert(r.name.clone(), c.clone());
    config::save(&cfg)?;
    e.discovering.lock().unwrap().insert(r.name.clone(), None);
    let (engine, name) = (e.clone(), r.name.clone());
    tokio::spawn(async move {
        let outcome =
            match tokio::time::timeout(Duration::from_secs(90), discover_into(&name, c, false))
                .await
            {
                Ok(Ok((_, found))) => Ok(found.notes),
                Ok(Err(err)) => Err(format!("{err:#}")),
                Err(_) => Err("discovery took more than 90s".into()),
            };
        let mut d = engine.discovering.lock().unwrap();
        match outcome {
            Ok(notes) => {
                d.remove(&name);
                engine.notes.lock().unwrap().insert(name, notes);
            }
            Err(err) => {
                d.insert(name, Some(err));
            }
        }
    });
    Ok(Json(
        json!({ "cluster": cluster_row(&r.name, &cfg.clusters[&r.name]), "discovering": true }),
    ))
}

async fn rediscover(State(e): State<Shared>, Path(name): Path<String>) -> R {
    let (mut c, client) = e.cluster(&name).await?;
    let mut found = discover::discover(&client).await?;
    apply(&mut c, &found);
    crate::grafana::auto_connect(&name, &c, &client, &mut found.notes).await;
    let mut cfg = config::load()?;
    cfg.clusters.insert(name.clone(), c.clone());
    config::save(&cfg)?;
    Ok(Json(
        json!({ "cluster": cluster_row(&name, &c), "notes": found.notes }),
    ))
}

async fn remove_cluster(State(e): State<Shared>, Path(name): Path<String>) -> R {
    // Its Grafana token revoked in Grafana when the admin login can be read (best effort).
    if crate::grafana::token(&name).is_some() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            if let Ok((c, client)) = e.cluster(&name).await
                && let Some(ep) = &c.grafana
            {
                let _ = crate::grafana::revoke(&client, ep, &name).await;
            }
        })
        .await;
    }
    let mut cfg = config::load()?;
    if cfg.clusters.remove(&name).is_none() {
        return Err(Fail(
            StatusCode::NOT_FOUND,
            format!("no cluster named {name}"),
        ));
    }
    config::save(&cfg)?;
    let _ = crate::grafana::forget_token(&name);
    e.clients.lock().await.remove(&name);
    Ok(Json(json!({ "ok": true })))
}

async fn overview(State(e): State<Shared>, Path(name): Path<String>, q: Q) -> R {
    let (c, client) = e.cluster(&name).await?;
    let focus: Option<Vec<String>> = q
        .get("ns")
        .map(|n| n.split(',').map(String::from).collect());
    let mut out = workloads::overview(&client, focus.as_deref()).await?;
    if c.argocd.is_some() {
        let repo = here(&q);
        match argo::list(&client, repo.as_ref()).await {
            Ok(apps) => out["apps"] = json!(apps),
            Err(err) => out["apps_error"] = json!(err.to_string()),
        }
    }
    out["cluster"] = cluster_row(&name, &c);
    Ok(Json(out))
}

async fn apps(State(e): State<Shared>, Path(name): Path<String>, q: Q) -> R {
    let (_, client) = e.cluster(&name).await?;
    let repo = here(&q);
    Ok(Json(
        json!({ "apps": argo::list(&client, repo.as_ref()).await? }),
    ))
}

async fn app(
    State(e): State<Shared>,
    Path((name, ns, app)): Path<(String, String, String)>,
    q: Q,
) -> R {
    let (_, client) = e.cluster(&name).await?;
    let repo = here(&q);
    Ok(Json(argo::get(&client, &ns, &app, repo.as_ref()).await?))
}

#[derive(Deserialize, Default)]
struct ActionReq {
    confirm: Option<String>,
    #[serde(default)]
    hard: bool,
    #[serde(default)]
    prune: bool,
}

async fn app_refresh(
    State(e): State<Shared>,
    Path((name, ns, app)): Path<(String, String, String)>,
    Json(r): Json<ActionReq>,
) -> R {
    let (_, client) = e.cluster(&name).await?;
    argo::refresh(&client, &ns, &app, r.hard).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn app_sync(
    State(e): State<Shared>,
    Path((name, ns, app)): Path<(String, String, String)>,
    Json(r): Json<ActionReq>,
) -> R {
    let (c, client) = e.cluster(&name).await?;
    guard(&name, &c, r.confirm.as_deref())?;
    argo::sync(&client, &ns, &app, r.prune).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn namespaces(State(e): State<Shared>, Path(name): Path<String>) -> R {
    let (_, client) = e.cluster(&name).await?;
    Ok(Json(
        json!({ "namespaces": workloads::namespaces(&client).await? }),
    ))
}

async fn list_workloads(State(e): State<Shared>, Path(name): Path<String>, q: Q) -> R {
    let (_, client) = e.cluster(&name).await?;
    Ok(Json(
        json!({ "workloads": workloads::workloads(&client, q.get("ns").map(String::as_str)).await? }),
    ))
}

async fn list_pods(State(e): State<Shared>, Path(name): Path<String>, q: Q) -> R {
    let (_, client) = e.cluster(&name).await?;
    let pods = workloads::pods(
        &client,
        q.get("ns").map(String::as_str),
        q.get("selector").map(String::as_str),
    )
    .await?;
    Ok(Json(json!({ "pods": pods })))
}

async fn list_events(State(e): State<Shared>, Path(name): Path<String>, q: Q) -> R {
    let (_, client) = e.cluster(&name).await?;
    let since = range_of(&q, 3600)?;
    let ev = workloads::events(
        &client,
        q.get("ns").map(String::as_str),
        q.get("name").map(String::as_str),
        since,
    )
    .await?;
    Ok(Json(json!({ "events": ev })))
}

async fn workload(
    State(e): State<Shared>,
    Path((name, kind, ns, w)): Path<(String, String, String, String)>,
) -> R {
    let (_, client) = e.cluster(&name).await?;
    let wl = workloads::workload(&client, &kind, &ns, &w).await?;
    let (pods, events) = tokio::join!(
        workloads::workload_pods(&client, &wl),
        workloads::events(&client, Some(&ns), Some(&w), 3 * 3600)
    );
    Ok(Json(
        json!({ "workload": wl, "pods": pods?, "events": events.unwrap_or_default() }),
    ))
}

fn log_opts(q: &HashMap<String, String>) -> Result<workloads::LogOpts, Fail> {
    Ok(workloads::LogOpts {
        since: q
            .get("since")
            .map(|s| k::parse_duration(s))
            .transpose()
            .map_err(|e| bad(e.to_string()))?,
        tail: q
            .get("tail")
            .and_then(|t| t.parse().ok())
            .unwrap_or(300)
            .clamp(1, 10_000),
        previous: q.get("previous").is_some_and(|p| p == "true"),
        container: q.get("container").cloned().filter(|c| !c.is_empty()),
        grep: q.get("grep").cloned(),
    })
}

/// A workload's logs: from the log backend when there is one (`source=backend`), else live from its pods.
async fn workload_logs(
    State(e): State<Shared>,
    Path((name, kind, ns, w)): Path<(String, String, String, String)>,
    q: Q,
) -> R {
    let (c, client) = e.cluster(&name).await?;
    let o = log_opts(&q)?;
    if q.get("source").is_some_and(|s| s == "backend") {
        let ep = c
            .logs
            .as_ref()
            .ok_or_else(|| bad("no log backend found in this cluster"))?;
        let sel = obs::Selector {
            namespace: ns.clone(),
            pod_re: obs::pod_regex(&kind, &w),
        };
        let query = obs::workload_log_query(ep, &sel, o.grep.as_deref());
        let before = q.get("before").and_then(|b| b.parse::<i128>().ok());
        let lines = obs::logs(
            &client,
            ep,
            &query,
            o.since.unwrap_or(3600),
            o.tail as usize,
            before,
        )
        .await?;
        let older = lines.len() >= o.tail as usize;
        return Ok(Json(
            json!({ "source": ep.kind, "query": query, "older": older, "lines": lines.into_iter().rev().map(|l| json!({
            "ts": l.ts.to_string(), "pod": l.labels.get("pod").or(l.labels.get("kubernetes.pod_name")), "line": l.line,
        })).collect::<Vec<_>>() }),
        ));
    }
    let wl = workloads::workload(&client, &kind, &ns, &w).await?;
    let pods = workloads::workload_pods(&client, &wl).await?;
    let pods: Vec<_> = match q.get("pod").filter(|p| !p.is_empty()) {
        Some(p) => pods.into_iter().filter(|x| &x.name == p).collect(),
        None => pods,
    };
    let lines = workloads::logs(&client, &ns, &pods, &o).await?;
    Ok(Json(json!({ "source": "pods", "lines": lines })))
}

async fn pod_logs(
    State(e): State<Shared>,
    Path((name, ns, pod)): Path<(String, String, String)>,
    q: Q,
) -> R {
    let (_, client) = e.cluster(&name).await?;
    let p = workloads::pods(&client, Some(&ns), None)
        .await?
        .into_iter()
        .find(|p| p.name == pod)
        .ok_or_else(|| Fail(StatusCode::NOT_FOUND, format!("not found: pod {pod}")))?;
    let lines = workloads::logs(&client, &ns, &[p], &log_opts(&q)?).await?;
    Ok(Json(json!({ "source": "pods", "lines": lines })))
}

async fn workload_metrics(
    State(e): State<Shared>,
    Path((name, kind, ns, w)): Path<(String, String, String, String)>,
    q: Q,
) -> R {
    let (c, client) = e.cluster(&name).await?;
    let ep = c
        .metrics
        .as_ref()
        .ok_or_else(|| bad("no metrics backend found in this cluster"))?;
    let sel = obs::Selector {
        namespace: ns,
        pod_re: obs::pod_regex(&kind, &w),
    };
    Ok(Json(
        obs::workload(&client, ep, &sel, range_of(&q, 3600)?).await?,
    ))
}

#[derive(Deserialize)]
struct QueryReq {
    query: String,
    range: Option<String>,
    step: Option<i64>,
    limit: Option<usize>,
}

async fn promql(State(e): State<Shared>, Path(name): Path<String>, Json(r): Json<QueryReq>) -> R {
    let (c, client) = e.cluster(&name).await?;
    let ep = c
        .metrics
        .as_ref()
        .ok_or_else(|| bad("no metrics backend found in this cluster"))?;
    let range = r
        .range
        .as_deref()
        .map(k::parse_duration)
        .transpose()
        .map_err(|e| bad(e.to_string()))?
        .unwrap_or(3600);
    Ok(Json(
        json!({ "series": obs::range(&client, ep, &r.query, range, r.step).await? }),
    ))
}

async fn logql(State(e): State<Shared>, Path(name): Path<String>, Json(r): Json<QueryReq>) -> R {
    let (c, client) = e.cluster(&name).await?;
    let ep = c
        .logs
        .as_ref()
        .ok_or_else(|| bad("no log backend found in this cluster"))?;
    let range = r
        .range
        .as_deref()
        .map(k::parse_duration)
        .transpose()
        .map_err(|e| bad(e.to_string()))?
        .unwrap_or(3600);
    Ok(Json(
        json!({ "kind": ep.kind, "lines": obs::logs(&client, ep, &r.query, range, r.limit.unwrap_or(500), None).await? }),
    ))
}

async fn diagnose(State(e): State<Shared>, Path(name): Path<String>, q: Q) -> R {
    let (_, client) = e.cluster(&name).await?;
    let report = if let Some(app) = q.get("app") {
        let (ns, n) = argo::find(&client, app).await?;
        why::app(&client, &ns, &n).await?
    } else {
        let (kind, ns, w) = (q.get("kind"), q.get("ns"), q.get("name"));
        let (Some(kind), Some(ns), Some(w)) = (kind, ns, w) else {
            return Err(bad("app, or kind, ns and name"));
        };
        why::workload(&client, kind, ns, w).await?
    };
    Ok(Json(json!({ "report": report, "text": report.text() })))
}

#[derive(Deserialize)]
struct HomeReq {
    folders: Vec<String>,
    /// `ns/name` of an Argo CD app.
    app: Option<String>,
    kind: Option<String>,
    ns: Option<String>,
    name: Option<String>,
}

/// Which of these folders (herdr's spaces) holds the repo behind an app or a workload, best first:
/// the code (an image named after the repo), then the manifests (the app's git source), then the name.
async fn homes(State(e): State<Shared>, Path(name): Path<String>, Json(r): Json<HomeReq>) -> R {
    let (_, client) = e.cluster(&name).await?;
    let (label, sources, images) = if let Some(app) = &r.app {
        let (ns, n) = app.split_once('/').ok_or_else(|| bad("app is ns/name"))?;
        let a = argo::get(&client, ns, n, None).await?["app"].clone();
        let list = |k: &str| -> Vec<String> {
            a[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        };
        (n.to_string(), list("sources"), list("images"))
    } else {
        let (Some(kind), Some(ns), Some(w)) = (&r.kind, &r.ns, &r.name) else {
            return Err(bad("app, or kind, ns and name"));
        };
        let wl = workloads::workload(&client, kind, ns, w).await?;
        let apps = argo::list(&client, None).await.unwrap_or_default();
        let sources = apps
            .iter()
            .find(|a| {
                a.destination.as_deref() == Some(ns.as_str())
                    && wl.images.iter().any(|i| a.images.contains(i))
            })
            .map(|a| a.sources.clone())
            .unwrap_or_default();
        (w.clone(), sources, wl.images)
    };
    let mut folders = r.folders.clone();
    folders.sort();
    folders.dedup();
    let found = tokio::task::spawn_blocking(move || {
        let rank = |why: &str| ["image", "source", "name"].iter().position(|x| *x == why);
        let mut found: Vec<(usize, Value)> = folders
            .iter()
            .filter(|f| !f.is_empty())
            .filter_map(|f| {
                let repo = repo::at(std::path::Path::new(f));
                let why = match repo::matches(&repo, &label, &sources, &images)? {
                    "source" if images.iter().any(|i| repo::image_named(&repo, i)) => "image",
                    why => why,
                };
                Some((
                    rank(why).unwrap_or(9),
                    json!({ "folder": f, "repo": repo.name, "remote": repo.remote, "why": why }),
                ))
            })
            .collect();
        found.sort_by_key(|(r, _)| *r);
        (
            found.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
            sources,
            images,
        )
    })
    .await
    .map_err(|e| bad(e.to_string()))?;
    Ok(Json(
        json!({ "homes": found.0, "sources": found.1, "images": found.2 }),
    ))
}

async fn restart(
    State(e): State<Shared>,
    Path((name, kind, ns, w)): Path<(String, String, String, String)>,
    Json(r): Json<ActionReq>,
) -> R {
    let (c, client) = e.cluster(&name).await?;
    guard(&name, &c, r.confirm.as_deref())?;
    workloads::restart(&client, &kind, &ns, &w).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_pod(
    State(e): State<Shared>,
    Path((name, ns, pod)): Path<(String, String, String)>,
    q: Q,
) -> R {
    let (c, client) = e.cluster(&name).await?;
    guard(&name, &c, q.get("confirm").map(String::as_str))?;
    workloads::delete_pod(&client, &ns, &pod).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn object(State(e): State<Shared>, Path(name): Path<String>, q: Q) -> R {
    let (_, client) = e.cluster(&name).await?;
    let kind = q.get("kind").ok_or_else(|| bad("kind is needed"))?;
    let n = q.get("name").ok_or_else(|| bad("name is needed"))?;
    let o = workloads::object(
        &client,
        q.get("group").map_or("", String::as_str),
        kind,
        q.get("ns").map(String::as_str),
        n,
    )
    .await?;
    Ok(Json(o))
}

#[derive(Deserialize, Default)]
struct ConnectReq {
    confirm: Option<String>,
}

/// `vigie grafana-connect` from the panel: the admin login read from the cluster, a Viewer token
/// made with it. When the login can't be read, the CLI (which asks for the password) is the way.
async fn connect_grafana(
    State(e): State<Shared>,
    Path(name): Path<String>,
    body: Option<Json<ConnectReq>>,
) -> R {
    let r = body.map(|b| b.0).unwrap_or_default();
    let (mut c, client) = e.cluster(&name).await?;
    if c.prod() && r.confirm.as_deref() != Some(name.as_str()) {
        return Err(bad(format!("{name} is prod: type its name to confirm")));
    }
    let ep = match c.grafana.clone() {
        Some(g) => g,
        None => {
            let services = kube::Api::<k8s_openapi::api::core::v1::Service>::all(client.clone())
                .list(&Default::default())
                .await
                .map_err(|e| bad(format!("{}", k::explain(e))))?
                .items;
            crate::grafana::find(&client, &services)
                .await
                .ok_or_else(|| bad("no Grafana found in this cluster (`vigie grafana-connect --url <its URL>`)"))?
        }
    };
    let token = crate::grafana::connect_auto(&client, &ep, &name).await.map_err(|e| {
        bad(format!("{e:#}. Run `vigie grafana-connect {name}` in a terminal: it asks for the admin password (used once), or takes a token with --token-stdin"))
    })?;
    let n = crate::grafana::check(&client, &ep, &token)
        .await
        .map_err(|e| bad(format!("the new token doesn't work: {e:#}")))?;
    crate::grafana::save_token(&name, &token)?;
    c.grafana = Some(ep.clone());
    let mut cfg = config::load()?;
    cfg.clusters.insert(name.clone(), c);
    config::save(&cfg)?;
    Ok(Json(json!({ "grafana": ep.describe(), "dashboards": n })))
}

async fn list_dashboards(State(e): State<Shared>, Path(name): Path<String>, q: Q) -> R {
    let (c, client) = e.cluster(&name).await?;
    let all = e
        .dashboards
        .get(&name, &c, &client, q.contains_key("fresh"))
        .await?;
    Ok(Json(
        json!({ "dashboards": all.iter().map(dashboards::summary).collect::<Vec<_>>() }),
    ))
}

#[derive(Deserialize)]
struct RenderReq {
    id: String,
    namespace: Option<String>,
    kind: Option<String>,
    name: Option<String>,
    range: Option<String>,
    /// Only these panels (by index); with `layout`, none: just what to lay out.
    panels: Option<Vec<usize>>,
    #[serde(default)]
    layout: bool,
}

async fn render_dashboard(
    State(e): State<Shared>,
    Path(name): Path<String>,
    Json(r): Json<RenderReq>,
) -> R {
    let (c, client) = e.cluster(&name).await?;
    let all = e.dashboards.get(&name, &c, &client, false).await?;
    let d = dashboards::find(&all, &r.id)?;
    if r.layout {
        return Ok(Json(dashboards::layout(d)));
    }
    let range = r
        .range
        .as_deref()
        .map(k::parse_duration)
        .transpose()
        .map_err(|e| bad(e.to_string()))?
        .unwrap_or(3600);
    let workload = r.kind.as_deref().zip(r.name.as_deref());
    let vars = dashboards::context(r.namespace.as_deref(), workload);
    Ok(Json(
        dashboards::render_for(&client, &name, &c, d, &vars, range, r.panels.as_deref())
            .await
            .map_err(|e| bad(format!("{e:#}")))?,
    ))
}

/// Where a commit (`rev`, HEAD by default) of the repo at `cwd` is, on every cluster but prod ones
/// (`cluster` names one).
async fn deploys(State(e): State<Shared>, q: Q) -> R {
    let cwd = q
        .get("cwd")
        .filter(|c| !c.is_empty())
        .ok_or_else(|| bad("cwd is needed"))?;
    let dir = std::path::PathBuf::from(cwd);
    let repo = repo::at(&dir);
    let rev = q.get("rev").map_or("HEAD", String::as_str);
    let settle = k::parse_duration(q.get("settle").map_or("2m", String::as_str))
        .map_err(|e| bad(e.to_string()))?;
    let commit = deploy::commit(&dir, rev, &repo)?;
    let cfg = config::load()?;
    let mut clusters = vec![];
    let mut not_followed = vec![];
    for (n, c) in &cfg.clusters {
        match q.get("cluster") {
            Some(w) if w != n => continue,
            None if c.prod() => {
                not_followed.push(n.clone());
                continue;
            }
            _ => {}
        }
        if let Ok((c, client)) = e.cluster(n).await {
            clusters.push((n.clone(), c, client));
        }
    }
    let (follows, errors) = deploy::everywhere(&clusters, &commit, &repo, settle).await?;
    Ok(Json(json!({
        "commit": commit, "follows": follows, "not_followed": not_followed,
        "errors": errors.into_iter().collect::<HashMap<_, _>>(),
    })))
}

/// What should alert now, in every cluster that alerts; checked at most every 20 s.
async fn current_alerts(State(e): State<Shared>, q: Q) -> R {
    let cwd = q.get("cwd").cloned().unwrap_or_default();
    if let Some((at, v)) = e.alerts.lock().await.get(&cwd)
        && at.elapsed() < Duration::from_secs(20)
    {
        return Ok(Json(v.clone()));
    }
    let cfg = config::load()?;
    let repo = here(&q);
    let mut list = vec![];
    let mut errors = serde_json::Map::new();
    if cfg.alerts.enabled {
        let names: Vec<(String, Cluster)> = cfg
            .clusters
            .iter()
            .filter(|(_, c)| c.alerts != Some(false))
            .map(|(n, c)| (n.clone(), c.clone()))
            .collect();
        let jobs = names.iter().map(|(n, c)| {
            let (e, cfg, repo) = (&e, &cfg, repo.as_ref());
            async move {
                let client = e.cluster(n).await.map(|(_, client)| client);
                match client {
                    Ok(client) => (
                        n.clone(),
                        alerts::check(n, c, &client, &cfg.alerts, repo)
                            .await
                            .map_err(|e| e.to_string()),
                    ),
                    Err(f) => (n.clone(), Err(f.1)),
                }
            }
        });
        for (n, r) in futures::future::join_all(jobs).await {
            match r {
                Ok(a) => list.extend(a),
                Err(err) => {
                    errors.insert(n, json!(err));
                }
            }
        }
    }
    let v = json!({ "enabled": cfg.alerts.enabled, "resolved": cfg.alerts.resolved, "alerts": list, "errors": errors });
    e.alerts
        .lock()
        .await
        .insert(cwd, (Instant::now(), v.clone()));
    Ok(Json(v))
}

async fn auth(State(e): State<Shared>, req: Request, next: Next) -> Response {
    let allowed = {
        let header = |name| req.headers().get(name).and_then(|h| h.to_str().ok());
        e.info
            .allows(header(header::HOST), header(header::AUTHORIZATION))
    };
    if !allowed {
        return Fail(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response();
    }
    *e.last.lock().unwrap() = Instant::now();
    next.run(req).await
}

pub fn run() -> Result<()> {
    let lifecycle = lifecycle();
    let Some(_lock) = lifecycle.lock()? else {
        anyhow::bail!("another vigie serve is running (vigie serve --stop stops it)");
    };
    let _ = crate::panel::PANEL.refresh();
    crate::update::watch();
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let info = lifecycle.publish(port)?;
        let engine = Arc::new(Engine {
            info: info.clone(),
            discovering: Default::default(),
            notes: Default::default(),
            alerts: Default::default(),
            dashboards: Default::default(),
            clients: Default::default(),
            last: Mutex::new(Instant::now()),
            stop: tokio::sync::Notify::new(),
        });
        let c = "/clusters/{c}";
        let api = Router::new()
            .route("/health", get(health))
            .route("/shutdown", post(shutdown))
            .route("/clusters", get(clusters).post(add_cluster))
            .route("/contexts", get(contexts))
            .route("/alerts", get(current_alerts))
            .route("/deploys", get(deploys))
            .route(c, delete(remove_cluster))
            .route(&format!("{c}/discover"), post(rediscover))
            .route(&format!("{c}/overview"), get(overview))
            .route(&format!("{c}/apps"), get(apps))
            .route(&format!("{c}/apps/{{ns}}/{{app}}"), get(app))
            .route(
                &format!("{c}/apps/{{ns}}/{{app}}/refresh"),
                post(app_refresh),
            )
            .route(&format!("{c}/apps/{{ns}}/{{app}}/sync"), post(app_sync))
            .route(&format!("{c}/namespaces"), get(namespaces))
            .route(&format!("{c}/workloads"), get(list_workloads))
            .route(
                &format!("{c}/workloads/{{kind}}/{{ns}}/{{name}}"),
                get(workload),
            )
            .route(
                &format!("{c}/workloads/{{kind}}/{{ns}}/{{name}}/logs"),
                get(workload_logs),
            )
            .route(
                &format!("{c}/workloads/{{kind}}/{{ns}}/{{name}}/metrics"),
                get(workload_metrics),
            )
            .route(
                &format!("{c}/workloads/{{kind}}/{{ns}}/{{name}}/restart"),
                post(restart),
            )
            .route(&format!("{c}/pods"), get(list_pods))
            .route(&format!("{c}/pods/{{ns}}/{{pod}}"), delete(delete_pod))
            .route(&format!("{c}/pods/{{ns}}/{{pod}}/logs"), get(pod_logs))
            .route(&format!("{c}/events"), get(list_events))
            .route(&format!("{c}/promql"), post(promql))
            .route(&format!("{c}/logql"), post(logql))
            .route(&format!("{c}/why"), get(diagnose))
            .route(&format!("{c}/homes"), post(homes))
            .route(&format!("{c}/object"), get(object))
            .route(&format!("{c}/dashboards"), get(list_dashboards))
            .route(&format!("{c}/grafana/connect"), post(connect_grafana))
            .route(&format!("{c}/dashboards/render"), post(render_dashboard))
            .layer(middleware::from_fn_with_state(engine.clone(), auth))
            .layer(tower_http::catch_panic::CatchPanicLayer::custom(
                |err: Box<dyn std::any::Any + Send>| {
                    let msg = err
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| err.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_default();
                    eprintln!("vigie serve: a request panicked: {msg}");
                    Fail(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("vigie hit a bug: {msg} (see ~/.local/state/vigie/serve.log)"),
                    )
                    .into_response()
                },
            ))
            .with_state(engine.clone());
        eprintln!("vigie serve {VERSION} on {}", info.url);
        let watcher = engine.clone();
        let idle = async move {
            loop {
                tokio::select! {
                    _ = watcher.stop.notified() => break,
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {
                        if watcher.last.lock().unwrap().elapsed() > IDLE { break; }
                    }
                }
            }
        };
        axum::serve(listener, api)
            .with_graceful_shutdown(idle)
            .await?;
        lifecycle.retire(&info);
        anyhow::Ok(())
    })
}
