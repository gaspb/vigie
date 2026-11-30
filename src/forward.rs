//! When the API server cannot reach a service (a NetworkPolicy that only lets pods in, say), a
//! port-forward to one of its ready pods: it goes through the kubelet, inside the pod's network, so
//! the policy doesn't apply. Connections stay open and are reused (a dashboard runs dozens of
//! queries), at most POOL at once per service; which pod a service leads to is kept for a minute.

use crate::kube::explain;
use anyhow::{Context, Result, bail};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Api;
use kube::api::ListParams;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The services (`ns/name:port`) that only answered through a port-forward, so later requests
/// skip the API server's proxy.
static FORWARDED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub fn known(service: &str) -> bool {
    FORWARDED.lock().unwrap().contains(service)
}

pub fn remember(service: &str) {
    FORWARDED.lock().unwrap().insert(service.to_string());
}

fn ready(p: &Pod) -> bool {
    p.metadata.deletion_timestamp.is_none()
        && p.status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|cs| cs.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
}

/// The pod and its port behind `ns/name:port`.
async fn target(client: &kube::Client, service: &str) -> Result<(String, String, u16)> {
    let (ns, rest) = service
        .split_once('/')
        .context("service should be namespace/name:port")?;
    let (name, port) = rest.split_once(':').unwrap_or((rest, ""));
    let svc = Api::<Service>::namespaced(client.clone(), ns)
        .get(name)
        .await
        .map_err(explain)?;
    let spec = svc.spec.unwrap_or_default();
    let selector = spec
        .selector
        .filter(|s| !s.is_empty())
        .with_context(|| format!("{service} selects no pods"))?;
    let sp = spec
        .ports
        .unwrap_or_default()
        .into_iter()
        .find(|p| port.is_empty() || p.port.to_string() == port || p.name.as_deref() == Some(port))
        .with_context(|| format!("{service}: no such port"))?;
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
        .find(ready)
        .with_context(|| format!("{service} has no ready pod"))?;
    let port = match sp.target_port.unwrap_or(IntOrString::Int(sp.port)) {
        IntOrString::Int(p) => p,
        IntOrString::String(named) => pod
            .spec
            .iter()
            .flat_map(|s| &s.containers)
            .flat_map(|c| c.ports.iter().flatten())
            .find(|p| p.name.as_deref() == Some(named.as_str()))
            .map(|p| p.container_port)
            .with_context(|| format!("{service}: no container port named {named}"))?,
    };
    Ok((
        ns.into(),
        pod.metadata.name.unwrap_or_default(),
        port as u16,
    ))
}

const POOL: usize = 6;
const IDLE: Duration = Duration::from_secs(50);
const TARGET_FOR: Duration = Duration::from_secs(60);

type Target = (String, String, u16);

struct Conn {
    sender: hyper::client::conn::http1::SendRequest<Full<Bytes>>,
    pf: kube::api::Portforwarder,
    last: Instant,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.pf.abort();
    }
}

static TARGETS: LazyLock<Mutex<HashMap<String, (Instant, Target)>>> =
    LazyLock::new(Default::default);
static IDLE_CONNS: LazyLock<Mutex<HashMap<String, Vec<Conn>>>> = LazyLock::new(Default::default);
static SLOTS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>> =
    LazyLock::new(Default::default);

async fn cached_target(client: &kube::Client, service: &str) -> Result<Target> {
    if let Some((at, t)) = TARGETS.lock().unwrap().get(service)
        && at.elapsed() < TARGET_FOR
    {
        return Ok(t.clone());
    }
    let t = target(client, service).await?;
    TARGETS
        .lock()
        .unwrap()
        .insert(service.into(), (Instant::now(), t.clone()));
    Ok(t)
}

fn forget(service: &str) {
    TARGETS.lock().unwrap().remove(service);
    IDLE_CONNS.lock().unwrap().remove(service);
}

async fn open(client: &kube::Client, service: &str) -> Result<Conn> {
    let (ns, pod, port) = cached_target(client, service).await?;
    let mut pf = Api::<Pod>::namespaced(client.clone(), &ns)
        .portforward(&pod, &[port])
        .await
        .map_err(explain)?;
    let stream = pf
        .take_stream(port)
        .context("port-forward gave no stream")?;
    let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    Ok(Conn {
        sender,
        pf,
        last: Instant::now(),
    })
}

fn idle(service: &str) -> Option<Conn> {
    let mut all = IDLE_CONNS.lock().unwrap();
    let list = all.get_mut(service)?;
    while let Some(c) = list.pop() {
        if c.last.elapsed() < IDLE && !c.sender.is_closed() {
            return Some(c);
        }
    }
    None
}

/// A request to send over a forwarded connection.
pub struct Req<'a> {
    pub method: http::Method,
    pub path: &'a str,
    pub headers: &'a [(&'a str, String)],
    pub body: Option<&'a [u8]>,
}

async fn send(conn: &mut Conn, r: &Req<'_>) -> Result<(http::StatusCode, String)> {
    conn.sender.ready().await?;
    let mut req = http::Request::builder()
        .method(r.method.clone())
        .uri(r.path)
        .header(http::header::HOST, "localhost");
    for (k, v) in r.headers {
        req = req.header(*k, v);
    }
    if r.body.is_some() {
        req = req.header(http::header::CONTENT_TYPE, "application/json");
    }
    let req = req.body(Full::new(Bytes::copy_from_slice(
        r.body.unwrap_or_default(),
    )))?;
    let res = conn.sender.send_request(req).await?;
    let status = res.status();
    let body = res.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

/// GET `path` (with its query) on one of the service's pods.
pub async fn get(client: &kube::Client, service: &str, path: &str) -> Result<String> {
    let req = Req {
        method: http::Method::GET,
        path,
        headers: &[],
        body: None,
    };
    let (status, text) = request(client, service, &req).await?;
    if !status.is_success() {
        bail!(
            "{service} answered {status}: {}",
            text.chars().take(300).collect::<String>()
        );
    }
    Ok(text)
}

/// A request on one of the service's pods, and its answer whatever the status.
pub async fn request(
    client: &kube::Client,
    service: &str,
    req: &Req<'_>,
) -> Result<(http::StatusCode, String)> {
    let slots = SLOTS
        .lock()
        .unwrap()
        .entry(service.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(POOL)))
        .clone();
    let _slot = slots.acquire_owned().await?;
    // A reused connection may have closed meanwhile, or its pod gone: one more try, afresh.
    let reused = idle(service);
    let fresh = reused.is_none();
    let mut conn = match reused {
        Some(c) => c,
        None => open(client, service).await?,
    };
    let answer = match send(&mut conn, req).await {
        Ok(a) => a,
        Err(_) if !fresh => {
            forget(service);
            conn = open(client, service).await?;
            send(&mut conn, req).await?
        }
        Err(e) => {
            forget(service);
            return Err(e);
        }
    };
    conn.last = Instant::now();
    if !conn.sender.is_closed() {
        IDLE_CONNS
            .lock()
            .unwrap()
            .entry(service.to_string())
            .or_default()
            .push(conn);
    }
    Ok(answer)
}
