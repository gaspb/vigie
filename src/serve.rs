//! `vigie serve`: the engine behind the herdr panel. 127.0.0.1 only, a random token on every
//! request, one per user, stops after an hour without requests.

use crate::config::{self, Cluster};
use crate::{argo, discover, kube as k, obs, repo, why, workloads};
use anyhow::{Context, Result};
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const IDLE: Duration = Duration::from_secs(3600);

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Info {
    pub url: String,
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub version: String,
    #[serde(default)]
    pub build: String,
}

fn build_id() -> String {
    std::env::current_exe()
        .and_then(fs::metadata)
        .map(|m| {
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            format!("{t}-{}", m.len())
        })
        .unwrap_or_default()
}

pub fn dir() -> PathBuf {
    std::env::var_os("VIGIE_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::scope::state_home().join("vigie"))
}

fn info_file() -> PathBuf {
    dir().join("serve.json")
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .expect("/dev/urandom is readable");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn private_dir() -> Result<PathBuf> {
    let d = dir();
    fs::create_dir_all(&d).with_context(|| format!("cannot create {}", d.display()))?;
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
    Ok(d)
}

fn write_info(info: &Info) -> Result<()> {
    let path = info_file();
    let tmp = path.with_extension("tmp");
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(serde_json::to_string(info)?.as_bytes())?;
    fs::rename(tmp, path)?;
    Ok(())
}

fn read_info() -> Option<Info> {
    serde_json::from_str(&fs::read_to_string(info_file()).ok()?).ok()
}

/// A tiny client for asking a running engine about itself.
fn call(info: &Info, method: &str, path: &str) -> Option<(u16, String)> {
    let addr = format!("127.0.0.1:{}", info.port).parse().ok()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        info.port, info.token
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut resp = String::new();
    s.read_to_string(&mut resp).ok()?;
    let status = resp.split_whitespace().nth(1)?.parse().ok()?;
    Some((
        status,
        resp.split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default(),
    ))
}

fn current(info: &Info) -> Option<bool> {
    let (status, body) = call(info, "GET", "/health")?;
    if status != 200 {
        return None;
    }
    let v: Value = serde_json::from_str(&body).ok()?;
    Some(v["version"] == VERSION && v["build"] == build_id())
}

fn lock() -> Result<Option<fs::File>> {
    let f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(private_dir()?.join("serve.lock"))?;
    use std::os::fd::AsRawFd;
    let ok = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    Ok(ok.then_some(f))
}

pub fn stop() -> bool {
    let Some(info) = read_info() else {
        return false;
    };
    let asked = call(&info, "POST", "/shutdown").is_some_and(|(s, _)| s == 200);
    let deadline = Instant::now() + Duration::from_secs(10);
    while asked && Instant::now() < deadline && call(&info, "GET", "/health").is_some() {
        std::thread::sleep(Duration::from_millis(50));
    }
    asked
}

/// Starts the engine in the background unless a current one runs; prints how to reach it.
pub fn ensure() -> Result<()> {
    if let Some(info) = read_info() {
        match current(&info) {
            Some(true) => {
                println!("{}", serde_json::to_string(&info)?);
                return Ok(());
            }
            Some(false) => {
                stop();
            }
            None => {}
        }
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(private_dir()?.join("serve.log"))?;
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = fs::remove_file(info_file());
    let mut child = cmd.spawn().context("cannot start vigie serve")?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Some(info) = read_info()
            && current(&info) == Some(true)
        {
            println!("{}", serde_json::to_string(&info)?);
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            anyhow::bail!(
                "vigie serve exited ({status}); see {}",
                dir().join("serve.log").display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::bail!(
        "vigie serve didn't start in 15s; see {}",
        dir().join("serve.log").display()
    )
}

struct Engine {
    token: String,
    host: String,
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
    Json(json!({ "version": VERSION, "build": build_id() }))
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
        "discovered": c.discovered,
        "safe": c.safe(), "prod": c.prod(),
    })
}

async fn clusters(q: Q) -> R {
    let cfg = config::load()?;
    let repo = here(&q);
    Ok(Json(json!({
        "clusters": cfg.clusters.iter().map(|(n, c)| cluster_row(n, c)).collect::<Vec<_>>(),
        "default": cfg.default,
        "file": config::path(),
        "repo": repo.map(|r| json!({ "name": r.name, "remote": r.remote })),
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
pub async fn add(
    name: &str,
    context: Option<&str>,
    stage: Option<&str>,
    kubeconfig: Option<&str>,
) -> Result<(Cluster, discover::Found)> {
    let context = k::resolve_context(context.unwrap_or(name), kubeconfig)?;
    let mut c = Cluster {
        stage: stage
            .map(String::from)
            .unwrap_or_else(|| config::guess_stage(&context).into()),
        context,
        kubeconfig: kubeconfig.map(String::from),
        ..Default::default()
    };
    let client = k::client(&c).await?;
    let found = discover::discover(&client).await?;
    apply(&mut c, &found);
    let mut cfg = config::load()?;
    cfg.clusters.insert(name.to_string(), c.clone());
    config::save(&cfg)?;
    Ok((c, found))
}

pub fn apply(c: &mut Cluster, f: &discover::Found) {
    c.argocd = f.argocd.clone();
    c.metrics = f
        .metrics
        .clone()
        .or(c.metrics.take().filter(|m| m.url.is_some()));
    c.logs = f.logs.clone().or(c.logs.take().filter(|m| m.url.is_some()));
    c.discovered = Some(k::now() as u64);
}

async fn add_cluster(Json(r): Json<AddReq>) -> R {
    let (c, found) = add(&r.name, r.context.as_deref(), r.stage.as_deref(), None).await?;
    Ok(Json(
        json!({ "cluster": cluster_row(&r.name, &c), "notes": found.notes }),
    ))
}

async fn rediscover(State(e): State<Shared>, Path(name): Path<String>) -> R {
    let (mut c, client) = e.cluster(&name).await?;
    let found = discover::discover(&client).await?;
    apply(&mut c, &found);
    let mut cfg = config::load()?;
    cfg.clusters.insert(name.clone(), c.clone());
    config::save(&cfg)?;
    Ok(Json(
        json!({ "cluster": cluster_row(&name, &c), "notes": found.notes }),
    ))
}

async fn remove_cluster(State(e): State<Shared>, Path(name): Path<String>) -> R {
    let mut cfg = config::load()?;
    if cfg.clusters.remove(&name).is_none() {
        return Err(Fail(
            StatusCode::NOT_FOUND,
            format!("no cluster named {name}"),
        ));
    }
    config::save(&cfg)?;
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
        tail: q.get("tail").and_then(|t| t.parse().ok()).unwrap_or(300),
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
        let lines = obs::logs(
            &client,
            ep,
            &query,
            o.since.unwrap_or(3600),
            o.tail as usize,
        )
        .await?;
        return Ok(Json(
            json!({ "source": ep.kind, "query": query, "lines": lines.into_iter().rev().map(|l| json!({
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
        json!({ "kind": ep.kind, "lines": obs::logs(&client, ep, &r.query, range, r.limit.unwrap_or(500)).await? }),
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

async fn auth(State(e): State<Shared>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host_ok = headers.get(header::HOST).and_then(|h| h.to_str().ok()) == Some(e.host.as_str());
    let token_ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .is_some_and(|t| {
            t.len() == e.token.len()
                && t.bytes()
                    .zip(e.token.bytes())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                    == 0
        });
    if !host_ok || !token_ok {
        return Fail(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response();
    }
    *e.last.lock().unwrap() = Instant::now();
    next.run(req).await
}

pub fn run() -> Result<()> {
    let Some(_lock) = lock()? else {
        anyhow::bail!("another vigie serve is running (vigie serve --stop stops it)");
    };
    let _ = crate::panel::PANEL.refresh();
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let engine = Arc::new(Engine {
            token: random_hex(24),
            host: format!("127.0.0.1:{port}"),
            clients: Default::default(),
            last: Mutex::new(Instant::now()),
            stop: tokio::sync::Notify::new(),
        });
        let info = Info {
            url: format!("http://127.0.0.1:{port}"),
            port,
            token: engine.token.clone(),
            pid: std::process::id(),
            version: VERSION.into(),
            build: build_id(),
        };
        let c = "/clusters/{c}";
        let api = Router::new()
            .route("/health", get(health))
            .route("/shutdown", post(shutdown))
            .route("/clusters", get(clusters).post(add_cluster))
            .route("/contexts", get(contexts))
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
            .route(&format!("{c}/object"), get(object))
            .layer(middleware::from_fn_with_state(engine.clone(), auth))
            .with_state(engine.clone());
        write_info(&info)?;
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
        if read_info().is_some_and(|i| i.pid == std::process::id()) {
            let _ = fs::remove_file(info_file());
        }
        anyhow::Ok(())
    })
}
