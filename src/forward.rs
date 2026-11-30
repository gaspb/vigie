//! When the API server cannot reach a service (a NetworkPolicy that only lets pods in, say), a
//! port-forward to one of its ready pods: it goes through the kubelet, inside the pod's network, so
//! the policy doesn't apply. One HTTP/1 request over it, then it closes.

use crate::kube::explain;
use anyhow::{Context, Result, bail};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Api;
use kube::api::ListParams;
use std::collections::BTreeSet;
use std::sync::Mutex;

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

/// GET `path` (with its query) on one of the service's pods.
pub async fn get(client: &kube::Client, service: &str, path: &str) -> Result<String> {
    let (ns, pod, port) = target(client, service).await?;
    let mut pf = Api::<Pod>::namespaced(client.clone(), &ns)
        .portforward(&pod, &[port])
        .await
        .map_err(explain)?;
    let stream = pf
        .take_stream(port)
        .context("port-forward gave no stream")?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    let req = http::Request::get(path)
        .header(http::header::HOST, "localhost")
        .body(Empty::<Bytes>::new())?;
    let res = sender.send_request(req).await?;
    let status = res.status();
    let body = res.into_body().collect().await?.to_bytes();
    pf.abort();
    let text = String::from_utf8_lossy(&body).into_owned();
    if !status.is_success() {
        bail!(
            "{ns}/{pod}:{port} answered {status}: {}",
            text.chars().take(300).collect::<String>()
        );
    }
    Ok(text)
}
