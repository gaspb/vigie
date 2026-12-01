//! The cluster's Grafana, through its API: every dashboard it has (from files, git, its database,
//! not only ConfigMaps), every panel run by Grafana itself whatever its datasource (Prometheus,
//! Loki, ClickHouse, Postgres…). vigie logs in with a Viewer service account's token, which
//! `vigie grafana-connect` makes with Grafana's admin login (read where Grafana reads it, once) or
//! takes from you. Requests go through a port-forward (the API server's proxy drops the
//! Authorization header) or to a URL.

use crate::config::{self, Endpoint};
use crate::dashboards::{self, Dashboard};
use crate::forward;
use crate::kube::explain;
use anyhow::{Context, Result, bail};
use futures::StreamExt;
use k8s_openapi::api::core::v1::{EnvVar, Pod, Secret, Service};
use kube::Api;
use kube::api::ListParams;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

pub enum Auth<'a> {
    None,
    Basic(&'a str, &'a str),
    Bearer(&'a str),
}

fn b64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

impl Auth<'_> {
    fn header(&self) -> Option<String> {
        match self {
            Auth::None => None,
            Auth::Basic(u, p) => Some(format!("Basic {}", b64(format!("{u}:{p}").as_bytes()))),
            Auth::Bearer(t) => Some(format!("Bearer {t}")),
        }
    }
}

/// A call to Grafana's API; its JSON answer, or what went wrong.
pub async fn call(
    client: &kube::Client,
    ep: &Endpoint,
    auth: &Auth<'_>,
    method: http::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value> {
    let body = body.map(|b| b.to_string());
    let mut headers = vec![("Accept", "application/json".to_string())];
    if let Some(h) = auth.header() {
        headers.push(("Authorization", h));
    }
    let (status, text) = if let Some(base) = &ep.url {
        let url = format!("{}{path}", base.trim_end_matches('/'));
        let method = method.clone();
        tokio::task::spawn_blocking(move || -> Result<(u16, String)> {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(30)))
                .http_status_as_error(false)
                .build()
                .into();
            let mut res = match body {
                Some(b) => {
                    let mut r = agent.post(&url).content_type("application/json");
                    for (k, v) in &headers {
                        r = r.header(*k, v);
                    }
                    r.send(b.as_bytes())?
                }
                None => {
                    let mut r = if method == http::Method::DELETE {
                        agent.delete(&url)
                    } else {
                        agent.get(&url)
                    };
                    for (k, v) in &headers {
                        r = r.header(*k, v);
                    }
                    r.call()?
                }
            };
            Ok((res.status().as_u16(), res.body_mut().read_to_string()?))
        })
        .await??
    } else {
        let svc = ep
            .service
            .as_deref()
            .context("Grafana has neither service nor url")?;
        let req = forward::Req {
            method,
            path,
            headers: &headers,
            body: body.as_deref().map(str::as_bytes),
        };
        let (status, text) =
            tokio::time::timeout(Duration::from_secs(30), forward::request(client, svc, &req))
                .await
                .with_context(|| format!("Grafana ({svc}) did not answer in 30s"))??;
        (status.as_u16(), text)
    };
    let v: Value = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "message": text.chars().take(300).collect::<String>() }));
    if status >= 400 {
        // A query's own error is in its result.
        let why = v["message"]
            .as_str()
            .filter(|m| !m.trim().is_empty())
            .map(String::from)
            .or_else(|| {
                v["results"]
                    .as_object()?
                    .values()
                    .find_map(|r| r["error"].as_str().map(String::from))
            })
            .unwrap_or_else(|| v.to_string().chars().take(300).collect());
        bail!("Grafana answered {status} to {path}: {}", why.trim());
    }
    Ok(v)
}

/// Where Grafana is: a service whose name says so and that answers `/api/health`.
pub async fn find(client: &kube::Client, services: &[Service]) -> Option<Endpoint> {
    let skip = [
        "operator", "agent", "alloy", "renderer", "image", "headless", "mcp", "oncall", "-nb",
        "-ts",
    ];
    let mut candidates = vec![];
    for s in services {
        let (Some(ns), Some(name)) = (s.metadata.namespace.as_deref(), s.metadata.name.as_deref())
        else {
            continue;
        };
        let n = name.to_lowercase();
        if !n.contains("grafana") || skip.iter().any(|x| n.contains(x)) {
            continue;
        }
        let ports: Vec<i32> = s
            .spec
            .iter()
            .flat_map(|sp| sp.ports.iter().flatten())
            .map(|p| p.port)
            .collect();
        if let Some(p) = [3000, 80].into_iter().find(|p| ports.contains(p)) {
            candidates.push((
                n == "grafana",
                Endpoint {
                    kind: "grafana".into(),
                    service: Some(format!("{ns}/{name}:{p}")),
                    ..Default::default()
                },
            ));
        }
    }
    candidates.sort_by_key(|(exact, _)| !exact);
    for (_, ep) in candidates {
        let probe = call(
            client,
            &ep,
            &Auth::None,
            http::Method::GET,
            "/api/health",
            None,
        );
        if let Ok(Ok(v)) = tokio::time::timeout(Duration::from_secs(8), probe).await
            && v["database"].is_string()
        {
            return Some(ep);
        }
    }
    None
}

// ── the token ───────────────────────────────────────────────────────────

fn token_path(cluster: &str) -> PathBuf {
    config::home()
        .join("tokens")
        .join(format!("{cluster}.grafana"))
}

pub fn token(cluster: &str) -> Option<String> {
    std::fs::read_to_string(token_path(cluster))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

pub fn save_token(cluster: &str, token: &str) -> Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let p = token_path(cluster);
    let dir = p.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&p)?;
    f.write_all(token.as_bytes())?;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
    Ok(p)
}

pub fn forget_token(cluster: &str) -> Result<bool> {
    match std::fs::remove_file(token_path(cluster)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// An env var's value in a pod: literal, or from the Secret it names.
async fn env_value(client: &kube::Client, ns: &str, e: &EnvVar) -> Result<Option<String>> {
    if let Some(v) = &e.value {
        return Ok(Some(v.clone()));
    }
    let Some(r) = e
        .value_from
        .as_ref()
        .and_then(|f| f.secret_key_ref.as_ref())
    else {
        return Ok(None);
    };
    let secret = Api::<Secret>::namespaced(client.clone(), ns)
        .get(&r.name)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "cannot read the Secret {ns}/{} holding it: {}",
                r.name,
                explain(e)
            )
        })?;
    let bytes = secret
        .data
        .unwrap_or_default()
        .remove(&r.key)
        .with_context(|| format!("the Secret {ns}/{} has no key {}", r.name, r.key))?;
    Ok(Some(
        String::from_utf8(bytes.0)?
            .trim_end_matches('\n')
            .to_string(),
    ))
}

/// Grafana's admin user and password, read where Grafana reads them: its pod's environment.
pub async fn admin_login(client: &kube::Client, ep: &Endpoint) -> Result<(String, String)> {
    let svc = ep
        .service
        .as_deref()
        .context("Grafana is at a URL: vigie can't read its admin login from the cluster")?;
    let (ns, rest) = svc
        .split_once('/')
        .context("service should be namespace/name:port")?;
    let name = rest.split(':').next().unwrap_or(rest);
    let s = Api::<Service>::namespaced(client.clone(), ns)
        .get(name)
        .await
        .map_err(explain)?;
    let selector = s
        .spec
        .and_then(|sp| sp.selector)
        .filter(|s| !s.is_empty())
        .context("Grafana's service selects no pods")?;
    let labels = selector
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    let pod = Api::<Pod>::namespaced(client.clone(), ns)
        .list(&ListParams::default().labels(&labels))
        .await
        .map_err(explain)?
        .items
        .into_iter()
        .next()
        .context("Grafana has no pod")?;
    let containers = pod.spec.map(|s| s.containers).unwrap_or_default();
    let env: Vec<EnvVar> = containers
        .iter()
        .find(|c| c.name == "grafana")
        .or_else(|| {
            containers.iter().find(|c| {
                c.env
                    .iter()
                    .flatten()
                    .any(|e| e.name.starts_with("GF_SECURITY_ADMIN"))
            })
        })
        .and_then(|c| c.env.clone())
        .unwrap_or_default();
    let get = |n: &str| env.iter().find(|e| e.name == n).cloned();
    let user = match get("GF_SECURITY_ADMIN_USER") {
        Some(e) => env_value(client, ns, &e)
            .await?
            .unwrap_or_else(|| "admin".into()),
        None => "admin".into(),
    };
    let pass = get("GF_SECURITY_ADMIN_PASSWORD")
        .context("Grafana's pod doesn't take its admin password from its environment")?;
    let pass = env_value(client, ns, &pass)
        .await?
        .context("Grafana's admin password isn't a value vigie can read")?;
    Ok((user, pass))
}

/// The "vigie" service account's id (made when `create` and it's missing).
async fn service_account(
    client: &kube::Client,
    ep: &Endpoint,
    admin: &Auth<'_>,
    create: bool,
) -> Result<Option<i64>> {
    let found = call(
        client,
        ep,
        admin,
        http::Method::GET,
        "/api/serviceaccounts/search?query=vigie&perpage=50",
        None,
    )
    .await?;
    let existing = found["serviceAccounts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"] == "vigie")
        .and_then(|a| a["id"].as_i64());
    if existing.is_some() || !create {
        return Ok(existing);
    }
    let made = call(
        client,
        ep,
        admin,
        http::Method::POST,
        "/api/serviceaccounts",
        Some(&json!({ "name": "vigie", "role": "Viewer", "isDisabled": false })),
    )
    .await?;
    Ok(Some(made["id"].as_i64().context(
        "Grafana made the service account but gave no id",
    )?))
}

fn host() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "vigie".into())
}

/// Tokens this machine made for this cluster: `<host>-<cluster>-<time>`.
fn ours(name: &str, host: &str, cluster: &str) -> bool {
    name.strip_prefix(host)
        .and_then(|r| r.strip_prefix('-'))
        .and_then(|r| r.strip_prefix(cluster))
        .and_then(|r| r.strip_prefix('-'))
        .is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
}

/// Deletes the tokens this machine made for this cluster; how many.
async fn drop_ours(
    client: &kube::Client,
    ep: &Endpoint,
    admin: &Auth<'_>,
    id: i64,
    cluster: &str,
) -> Result<usize> {
    let path = format!("/api/serviceaccounts/{id}/tokens");
    let list = call(client, ep, admin, http::Method::GET, &path, None).await?;
    let host = host();
    let mut n = 0;
    for t in list.as_array().into_iter().flatten() {
        if let (Some(name), Some(tid)) = (t["name"].as_str(), t["id"].as_i64())
            && ours(name, &host, cluster)
        {
            call(
                client,
                ep,
                admin,
                http::Method::DELETE,
                &format!("{path}/{tid}"),
                None,
            )
            .await?;
            n += 1;
        }
    }
    Ok(n)
}

/// A new Viewer token for `cluster` (the "vigie" service account made if needed); the ones this
/// machine made before for it are deleted, so reconnecting doesn't pile them up.
pub async fn make_token(
    client: &kube::Client,
    ep: &Endpoint,
    cluster: &str,
    user: &str,
    pass: &str,
) -> Result<String> {
    let admin = Auth::Basic(user, pass);
    let id = service_account(client, ep, &admin, true)
        .await?
        .context("no service account")?;
    let _ = drop_ours(client, ep, &admin, id, cluster).await;
    let name = format!("{}-{cluster}-{}", host(), crate::kube::now());
    let made = call(
        client,
        ep,
        &admin,
        http::Method::POST,
        &format!("/api/serviceaccounts/{id}/tokens"),
        Some(&json!({ "name": name })),
    )
    .await?;
    made["key"]
        .as_str()
        .map(String::from)
        .context("Grafana gave no token")
}

/// Revokes in Grafana the tokens this machine made for `cluster`, with the admin login read from
/// the cluster; how many (the service account stays: other machines may use it).
pub async fn revoke(client: &kube::Client, ep: &Endpoint, cluster: &str) -> Result<usize> {
    let (user, pass) = admin_login(client, ep).await?;
    let admin = Auth::Basic(&user, &pass);
    match service_account(client, ep, &admin, false).await? {
        Some(id) => drop_ours(client, ep, &admin, id, cluster).await,
        None => Ok(0),
    }
}

/// A token made with the admin login read from the cluster (the CLI asks for it when this fails).
pub async fn connect_auto(client: &kube::Client, ep: &Endpoint, cluster: &str) -> Result<String> {
    let (user, pass) = admin_login(client, ep).await?;
    make_token(client, ep, cluster, &user, &pass).await
}

/// After discovery: Grafana found and not connected, on a cluster that isn't prod, connected at
/// once when its admin login can be read (prod waits for an explicit, confirmed connect).
pub async fn auto_connect(
    name: &str,
    c: &config::Cluster,
    client: &kube::Client,
    notes: &mut Vec<String>,
) {
    let Some(ep) = &c.grafana else { return };
    if token(name).is_some() {
        return;
    }
    if c.prod() {
        notes.push(format!("Grafana: found; `vigie grafana-connect {name} --confirm {name}` reads all its dashboards (it makes a read-only service account)"));
        return;
    }
    let made = async {
        let t = connect_auto(client, ep, name).await?;
        check(client, ep, &t).await?;
        save_token(name, &t)?;
        anyhow::Ok(())
    };
    match made.await {
        Ok(()) => notes.push("Grafana: connected (a read-only service account `vigie`): all its dashboards".into()),
        Err(e) => notes.push(format!("Grafana: found, not connected ({e:#}); `vigie grafana-connect {name}` asks for its admin password")),
    }
}

/// How many dashboards the token sees (it works when this answers).
pub async fn check(client: &kube::Client, ep: &Endpoint, token: &str) -> Result<usize> {
    let v = call(
        client,
        ep,
        &Auth::Bearer(token),
        http::Method::GET,
        "/api/search?type=dash-db&limit=5000",
        None,
    )
    .await?;
    Ok(v.as_array().map_or(0, Vec::len))
}

// ── dashboards ──────────────────────────────────────────────────────────

/// Every dashboard Grafana has, parsed like the cluster's (their panels' queries kept whole).
pub async fn dashboards(
    client: &kube::Client,
    ep: &Endpoint,
    token: &str,
) -> Result<Vec<Dashboard>> {
    let auth = Auth::Bearer(token);
    let hits = call(
        client,
        ep,
        &auth,
        http::Method::GET,
        "/api/search?type=dash-db&limit=5000",
        None,
    )
    .await?;
    let uids: Vec<String> = hits
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["uid"].as_str().map(String::from))
        .collect();
    let mut out: Vec<Dashboard> = futures::stream::iter(uids)
        .map(|uid| {
            let auth = Auth::Bearer(token);
            async move {
                let v = call(
                    client,
                    ep,
                    &auth,
                    http::Method::GET,
                    &format!("/api/dashboards/uid/{uid}"),
                    None,
                )
                .await
                .ok()?;
                dashboards::parse_grafana(&v["dashboard"], format!("grafana/{uid}"))
            }
        })
        .buffer_unordered(8)
        .filter_map(|d| async move { d })
        .collect()
        .await;
    out.sort_by(|a, b| a.title.cmp(&b.title));
    Ok(out)
}

#[derive(Clone, Debug)]
struct Ds {
    name: String,
    uid: String,
    kind: String,
    default: bool,
}

type DsCache = HashMap<String, (Instant, Vec<Ds>)>;
static DATASOURCES: LazyLock<Mutex<DsCache>> = LazyLock::new(Default::default);

/// The datasources the token can query (what Grafana's own front end is told), kept a minute.
async fn datasources(client: &kube::Client, ep: &Endpoint, token: &str) -> Result<Vec<Ds>> {
    let key = ep.describe();
    if let Some((at, list)) = DATASOURCES.lock().unwrap().get(&key)
        && at.elapsed() < Duration::from_secs(60)
    {
        return Ok(list.clone());
    }
    let v = call(
        client,
        ep,
        &Auth::Bearer(token),
        http::Method::GET,
        "/api/frontend/settings",
        None,
    )
    .await?;
    let list: Vec<Ds> = v["datasources"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, d)| Ds {
            name: name.clone(),
            uid: d["uid"].as_str().unwrap_or_default().into(),
            kind: d["type"].as_str().unwrap_or_default().into(),
            default: d["isDefault"] == true,
        })
        .collect();
    DATASOURCES
        .lock()
        .unwrap()
        .insert(key, (Instant::now(), list.clone()));
    Ok(list)
}

/// A panel's or query's datasource: by uid, by name, by a `$datasource` variable, or the default.
fn resolve(r: &Value, d: &Dashboard, all: &[Ds]) -> Option<Ds> {
    let default_of = |kind: Option<&str>| {
        let of_kind: Vec<&Ds> = all
            .iter()
            .filter(|x| kind.is_none_or(|k| x.kind == k))
            .collect();
        of_kind
            .iter()
            .find(|x| x.default)
            .or(of_kind.first())
            .map(|x| (*x).clone())
    };
    let by = |s: &str| all.iter().find(|x| x.uid == s || x.name == s).cloned();
    let var = |s: &str| -> Option<Ds> {
        let name = s
            .trim_start_matches('$')
            .trim_start_matches('{')
            .trim_end_matches('}');
        let t = d
            .templating
            .as_array()?
            .iter()
            .find(|t| t["name"] == name)?;
        let current = t["current"]["value"]
            .as_str()
            .or_else(|| t["current"]["text"].as_str());
        match current {
            Some(c) if c != "default" && !c.is_empty() => {
                by(c).or_else(|| default_of(t["query"].as_str()))
            }
            _ => default_of(t["query"].as_str()),
        }
    };
    match r {
        Value::Null => default_of(None),
        Value::String(s) if s.starts_with('$') => var(s),
        Value::String(s) => by(s),
        Value::Object(o) => match o.get("uid").and_then(Value::as_str) {
            Some(u) if u.starts_with('$') => var(u),
            Some(u) => by(u).or_else(|| {
                Some(Ds {
                    name: u.into(),
                    uid: u.into(),
                    kind: o
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    default: false,
                })
            }),
            None => default_of(o.get("type").and_then(Value::as_str)),
        },
        _ => None,
    }
}

/// A variable's values for non-PromQL queries, and whether Grafana quotes them (multi-value or
/// "All" variables in SQL become `'a','b'`).
#[derive(Clone, Debug, Default)]
pub struct VarValues {
    values: Vec<String>,
    quoted: bool,
}

fn format_var(v: &VarValues, how: Option<&str>) -> String {
    let quote = |c: char| {
        v.values
            .iter()
            .map(|x| format!("{c}{}{c}", x.replace(c, &format!("{c}{c}"))))
            .collect::<Vec<_>>()
            .join(",")
    };
    match how {
        Some("raw" | "csv") => v.values.join(","),
        Some("pipe") => v.values.join("|"),
        Some("regex") => format!("({})", v.values.join("|")),
        Some("doublequote") => quote('"'),
        Some("singlequote" | "sqlstring") => quote('\''),
        _ if v.quoted => quote('\''),
        _ => v.values.join(","),
    }
}

/// A non-PromQL query with its variables in: `${name}`, `${name:format}`, `[[name]]`, `$name`.
fn fill(text: &str, values: &HashMap<String, VarValues>) -> String {
    let mut out = text.to_string();
    let mut names: Vec<&String> = values.keys().collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for name in names {
        let v = &values[name];
        while let Some(at) = out.find(&format!("${{{name}:")) {
            let Some(end) = out[at..].find('}') else {
                break;
            };
            let how = out[at + name.len() + 3..at + end].to_string();
            out.replace_range(at..at + end + 1, &format_var(v, Some(&how)));
        }
        for form in [
            format!("${{{name}}}"),
            format!("[[{name}]]"),
            format!("${name}"),
        ] {
            out = out.replace(&form, &format_var(v, None));
        }
    }
    out
}

/// What each variable is, for non-PromQL queries: what you're looking at, else the dashboard's
/// current value, else every value (its custom options, or its query run by Grafana).
async fn var_values(
    client: &kube::Client,
    ep: &Endpoint,
    token: &str,
    d: &Dashboard,
    vars: &HashMap<String, Value>,
    all: &[Ds],
    span: (i64, i64),
) -> HashMap<String, VarValues> {
    let mut out: HashMap<String, VarValues> = HashMap::new();
    for t in d.templating.as_array().into_iter().flatten() {
        let (Some(name), Some(kind)) = (t["name"].as_str(), t["type"].as_str()) else {
            continue;
        };
        let quoted = t["multi"] == true || t["includeAll"] == true;
        let one = |v: String| VarValues {
            values: vec![v],
            quoted,
        };
        let current: Vec<String> = match &t["current"]["value"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect(),
            _ => vec![],
        };
        let current: Vec<String> = current
            .into_iter()
            .filter(|c| c != "$__all" && c != "All" && !c.is_empty())
            .collect();
        let value = match (kind, vars.get(name)) {
            ("datasource" | "adhoc", _) => continue,
            (_, Some(Value::String(s))) => Some(one(s.clone())),
            ("constant" | "textbox", _) => t["query"].as_str().map(|q| one(q.to_string())),
            _ if !current.is_empty() => Some(VarValues {
                values: current,
                quoted,
            }),
            _ if t["includeAll"] == true
                && t["allValue"].as_str().is_some_and(|a| !a.is_empty()) =>
            {
                Some(VarValues {
                    values: vec![t["allValue"].as_str().unwrap().into()],
                    quoted: false,
                })
            }
            ("custom" | "interval", _) => {
                let from_options: Vec<String> = t["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|o| o["value"].as_str().map(String::from))
                    .filter(|v| v != "$__all")
                    .collect();
                let values = if from_options.is_empty() {
                    t["query"]
                        .as_str()
                        .unwrap_or("")
                        .split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                } else {
                    from_options
                };
                Some(VarValues { values, quoted })
            }
            ("query", _) => variable_query(client, ep, token, t, d, &out, all, span)
                .await
                .map(|values| VarValues { values, quoted }),
            _ => None,
        };
        if let Some(mut v) = value {
            if v.values.is_empty() {
                // Nothing to pick from: a value that matches nothing, but keeps the SQL valid.
                v = VarValues {
                    values: vec![String::new()],
                    quoted: true,
                };
            }
            out.insert(name.to_string(), v);
        }
    }
    out
}

/// A query variable's values, its query run by Grafana (not for PromQL, which takes `.*`).
#[allow(clippy::too_many_arguments)]
async fn variable_query(
    client: &kube::Client,
    ep: &Endpoint,
    token: &str,
    t: &Value,
    d: &Dashboard,
    known: &HashMap<String, VarValues>,
    all: &[Ds],
    (from, to): (i64, i64),
) -> Option<Vec<String>> {
    let ds = resolve(&t["datasource"], d, all)?;
    if ds.kind == "prometheus" || ds.kind == "loki" {
        return None;
    }
    let mut target = match &t["query"] {
        Value::Object(o) => Value::Object(o.clone()),
        _ => json!({}),
    };
    let text = t["query"]
        .as_str()
        .map(String::from)
        .or_else(|| {
            TEXT_FIELDS
                .iter()
                .find_map(|f| target[*f].as_str().map(String::from))
        })
        .or_else(|| t["definition"].as_str().map(String::from))?;
    let text = fill(&text, known);
    target["refId"] = json!("A");
    target["rawSql"] = json!(text);
    target["queryType"] = json!("sql");
    target["format"] = if ds.kind.contains("clickhouse") {
        json!(1)
    } else {
        json!("table")
    };
    target["datasource"] = json!({ "uid": ds.uid, "type": ds.kind });
    let body = json!({ "queries": [target], "from": from.to_string(), "to": to.to_string() });
    let v = call(
        client,
        ep,
        &Auth::Bearer(token),
        http::Method::POST,
        "/api/ds/query",
        Some(&body),
    )
    .await
    .ok()?;
    let frames = v["results"]["A"]["frames"].as_array()?.clone();
    let mut values: Vec<String> = frames
        .iter()
        .filter_map(|f| f["data"]["values"].get(0)?.as_array().cloned())
        .flatten()
        .filter_map(|x| match x {
            Value::String(s) => Some(s),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect();
    values.dedup();
    Some(values)
}

const TEXT_FIELDS: &[&str] = &["expr", "rawSql", "query", "sql", "rawQuery", "queryText"];
const MAX_SERIES: usize = 8;
const MAX_ROWS: usize = 50;

fn cell(v: &Value) -> Value {
    match v {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => v.clone(),
        other => json!(other.to_string()),
    }
}

/// Grafana's data frames as series (when they have a time) or a table.
fn frames(
    list: &[Value],
    legend: Option<&str>,
    series: &mut Vec<Value>,
    table: &mut Option<Value>,
) {
    for f in list {
        let fields = f["schema"]["fields"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let values = f["data"]["values"].as_array().cloned().unwrap_or_default();
        let time = fields.iter().position(|x| x["type"] == "time");
        match time {
            Some(ti) => {
                for (fi, field) in fields
                    .iter()
                    .enumerate()
                    .filter(|(_, x)| x["type"] == "number")
                {
                    let labels = field["labels"].as_object().cloned().unwrap_or_default();
                    let from_legend = legend
                        .filter(|l| !l.is_empty() && *l != "__auto" && l.contains("{{"))
                        .map(|l| dashboards::legend(Some(l), &labels));
                    let name = from_legend
                        .or_else(|| {
                            field["config"]["displayNameFromDS"]
                                .as_str()
                                .map(String::from)
                        })
                        .or_else(|| (!labels.is_empty()).then(|| dashboards::legend(None, &labels)))
                        .or_else(|| {
                            f["schema"]["name"]
                                .as_str()
                                .filter(|n| !n.is_empty())
                                .map(String::from)
                        })
                        .unwrap_or_else(|| field["name"].as_str().unwrap_or("value").to_string());
                    let ts = values
                        .get(ti)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let vs = values
                        .get(fi)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let points: Vec<(f64, f64)> = ts
                        .iter()
                        .zip(vs.iter())
                        .filter_map(|(t, v)| Some((t.as_f64()? / 1000.0, v.as_f64()?)))
                        .collect();
                    series.push(json!({ "name": name, "points": points }));
                }
            }
            None if !fields.is_empty() => {
                let columns: Vec<String> = fields
                    .iter()
                    .map(|x| {
                        x["config"]["displayName"]
                            .as_str()
                            .or(x["name"].as_str())
                            .unwrap_or("")
                            .to_string()
                    })
                    .collect();
                let n = values.first().and_then(Value::as_array).map_or(0, Vec::len);
                let rows: Vec<Vec<Value>> = (0..n.min(MAX_ROWS))
                    .map(|r| values.iter().map(|col| cell(&col[r])).collect())
                    .collect();
                // One row of numbers reads as stats too.
                if n == 1 {
                    let now = crate::kube::now() as f64;
                    for (i, _) in fields
                        .iter()
                        .enumerate()
                        .filter(|(_, x)| x["type"] == "number")
                    {
                        if let Some(v) = values[i][0].as_f64() {
                            series.push(json!({ "name": columns[i], "points": [(now, v)] }));
                        }
                    }
                }
                table
                    .get_or_insert_with(|| json!({ "columns": columns, "rows": rows, "total": n }));
            }
            None => {}
        }
    }
}

/// One panel, each of its queries run by Grafana.
#[allow(clippy::too_many_arguments)]
async fn panel(
    client: &kube::Client,
    ep: &Endpoint,
    token: &str,
    d: &Dashboard,
    index: usize,
    vars: &HashMap<String, Value>,
    values: &HashMap<String, VarValues>,
    all: &[Ds],
    range: i64,
    step: i64,
) -> Value {
    let Some(p) = d.panels.get(index) else {
        return json!({ "index": index, "error": "no such panel" });
    };
    if let Some(text) = dashboards::text_panel(index, p) {
        return text;
    }
    let to = crate::kube::now() * 1000;
    let from = to - range * 1000;
    let jobs = p.queries.iter().map(|q| {
        let all = &all;
        async move {
            let mut target = q.target.clone();
            let r = if target["datasource"].is_null() {
                &p.datasource
            } else {
                &target["datasource"]
            };
            let ds =
                resolve(r, d, all).context("its datasource isn't one Grafana lets vigie query")?;
            if ds.kind == "-- Dashboard --"
                || ds.uid == "-- Dashboard --"
                || ds.kind == "datasource"
            {
                bail!("it reuses another panel's data");
            }
            // Every text in the query (its `interval` too), variables in.
            if let Some(o) = target.as_object_mut() {
                for (k, v) in o.iter_mut() {
                    let Some(text) = v.as_str().filter(|t| t.contains('$') || t.contains("[["))
                    else {
                        continue;
                    };
                    let filled = if ds.kind == "prometheus" && k == "expr" {
                        dashboards::expand(text, d, vars, range, step)
                    } else {
                        fill(text, values)
                    };
                    *v = json!(filled);
                }
            }
            if ds.kind == "prometheus" && target["range"].is_null() && target["instant"].is_null() {
                target["range"] = json!(true);
            }
            target["datasource"] = json!({ "uid": ds.uid, "type": ds.kind });
            target["intervalMs"] = json!(step * 1000);
            target["maxDataPoints"] = json!(240);
            let body =
                json!({ "queries": [target], "from": from.to_string(), "to": to.to_string() });
            let v = call(
                client,
                ep,
                &Auth::Bearer(token),
                http::Method::POST,
                "/api/ds/query",
                Some(&body),
            )
            .await?;
            let result = v["results"]
                .as_object()
                .and_then(|r| r.values().next())
                .cloned()
                .unwrap_or_default();
            if let Some(err) = result["error"].as_str() {
                bail!("{err}");
            }
            Ok((q, result["frames"].as_array().cloned().unwrap_or_default()))
        }
    });
    let mut series = vec![];
    let mut table = None;
    let mut errors = vec![];
    for r in futures::future::join_all(jobs).await {
        match r {
            Ok((q, fr)) => frames(&fr, q.legend.as_deref(), &mut series, &mut table),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    let total = series.len();
    series.truncate(MAX_SERIES);
    let empty = series.is_empty() && table.is_none();
    json!({
        "index": index, "title": p.title, "kind": p.kind, "unit": p.unit,
        "queries": p.queries.iter().map(|q| q.expr.clone()).collect::<Vec<_>>(),
        "series": series, "more": total.saturating_sub(MAX_SERIES), "table": table,
        "error": if empty { errors.first().cloned() } else { None },
    })
}

/// These panels (all when `only` is None), run by Grafana.
pub async fn render(
    client: &kube::Client,
    ep: &Endpoint,
    token: &str,
    d: &Dashboard,
    vars: &HashMap<String, Value>,
    range: i64,
    only: Option<&[usize]>,
) -> Value {
    let step = crate::obs::step_for(range);
    let indices: Vec<usize> = match only {
        Some(list) => list.to_vec(),
        None => (0..d.panels.len()).collect(),
    };
    let all = match datasources(client, ep, token).await {
        Ok(a) => a,
        Err(e) => {
            let err = format!("{e:#}");
            let panels: Vec<Value> = indices
                .iter()
                .map(|&i| json!({ "index": i, "error": err }))
                .collect();
            return json!({ "id": d.id, "title": d.title, "scope": d.scope, "range": range, "panels": panels });
        }
    };
    let to = crate::kube::now() * 1000;
    let values = var_values(client, ep, token, d, vars, &all, (to - range * 1000, to)).await;
    let panels = futures::future::join_all(
        indices
            .into_iter()
            .map(|i| panel(client, ep, token, d, i, vars, &values, &all, range, step)),
    )
    .await;
    json!({ "id": d.id, "title": d.title, "scope": d.scope, "range": range, "panels": panels })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_this_machine_made() {
        assert!(ours("box-md-stg-1764600000", "box", "md-stg"));
        assert!(!ours("box-1764600000", "box", "md-stg"));
        assert!(!ours("box-md-stg-t-1764600000", "box", "md-stg"));
        assert!(!ours("box-other-1764600000", "box", "md-stg"));
        assert!(!ours("laptop-md-stg-1764600000", "box", "md-stg"));
        assert!(!ours("box-md-stg-", "box", "md-stg"));
        assert!(!ours("boxer-1764600000", "box", "md-stg"));
    }

    #[test]
    fn base64() {
        assert_eq!(b64(b"admin:pw"), "YWRtaW46cHc=");
        assert_eq!(b64(b"ab"), "YWI=");
        assert_eq!(b64(b"abc"), "YWJj");
    }

    #[test]
    fn frames_become_series_or_a_table() {
        let ts = json!([{ "schema": { "fields": [
            { "name": "Time", "type": "time" },
            { "name": "Value", "type": "number", "labels": { "pod": "api-1" }, "config": { "displayNameFromDS": "api-1 cpu" } }
        ] }, "data": { "values": [[1000, 2000], [0.5, 1.5]] } }]);
        let (mut s, mut t) = (vec![], None);
        frames(ts.as_array().unwrap(), None, &mut s, &mut t);
        assert_eq!(s[0]["name"], "api-1 cpu");
        assert_eq!(s[0]["points"], json!([[1.0, 0.5], [2.0, 1.5]]));
        let tab = json!([{ "schema": { "fields": [{ "name": "query", "type": "string" }, { "name": "ms", "type": "number" }] },
            "data": { "values": [["select 1", "select 2"], [12, 40]] } }]);
        let (mut s, mut t) = (vec![], None);
        frames(tab.as_array().unwrap(), None, &mut s, &mut t);
        assert!(s.is_empty());
        assert_eq!(
            t.unwrap()["rows"],
            json!([["select 1", 12], ["select 2", 40]])
        );
    }
}
