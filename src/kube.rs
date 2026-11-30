//! Kubeconfig contexts, and a client per cluster.

use crate::config::Cluster;
use anyhow::{Context, Result};
use k8s_openapi::jiff::Timestamp;
use kube::config::{KubeConfigOptions, Kubeconfig};
use serde::Serialize;
use std::time::Duration;

#[derive(Serialize, Clone, Debug)]
pub struct ContextInfo {
    pub name: String,
    pub cluster: String,
    pub server: Option<String>,
    pub namespace: Option<String>,
    pub current: bool,
}

fn kubeconfig(path: Option<&str>) -> Result<Kubeconfig> {
    match path {
        Some(p) => {
            let p = herdr_kit::scope::expand(p, &std::env::current_dir().unwrap_or_default());
            Kubeconfig::read_from(&p).with_context(|| format!("cannot read {}", p.display()))
        }
        None => Kubeconfig::read()
            .context("cannot read your kubeconfig ($KUBECONFIG or ~/.kube/config)"),
    }
}

pub fn contexts(path: Option<&str>) -> Result<Vec<ContextInfo>> {
    let kc = kubeconfig(path)?;
    let current = kc.current_context.clone();
    Ok(kc
        .contexts
        .iter()
        .map(|c| {
            let ctx = c.context.as_ref();
            let cluster = ctx.map(|x| x.cluster.clone()).unwrap_or_default();
            let server = kc
                .clusters
                .iter()
                .find(|k| k.name == cluster)
                .and_then(|k| k.cluster.as_ref())
                .and_then(|k| k.server.clone());
            ContextInfo {
                name: c.name.clone(),
                cluster,
                server,
                namespace: ctx.and_then(|x| x.namespace.clone()),
                current: current.as_deref() == Some(c.name.as_str()),
            }
        })
        .collect())
}

/// The context a name stands for: itself, or the one context whose name contains it.
pub fn resolve_context(want: &str, path: Option<&str>) -> Result<String> {
    let all = contexts(path)?;
    if all.iter().any(|c| c.name == want) {
        return Ok(want.to_string());
    }
    let low = want.to_lowercase();
    let hits: Vec<_> = all
        .iter()
        .filter(|c| c.name.to_lowercase().contains(&low))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one.name.clone()),
        [] => anyhow::bail!(
            "no kubeconfig context matches {want:?}; `vigie contexts` lists them ({})",
            all.iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        many => anyhow::bail!(
            "{want:?} matches several contexts: {}; pass --context",
            many.iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub async fn client(c: &Cluster) -> Result<kube::Client> {
    let kc = kubeconfig(c.kubeconfig.as_deref())?;
    let opts = KubeConfigOptions {
        context: Some(c.context.clone()),
        ..Default::default()
    };
    let mut cfg = kube::Config::from_custom_kubeconfig(kc, &opts)
        .await
        .with_context(|| format!("cannot use context {}", c.context))?;
    cfg.connect_timeout = Some(Duration::from_secs(10));
    cfg.read_timeout = Some(Duration::from_secs(60));
    // kube retries 503/504/429 up to 15 times; a service proxy that can't reach its pods answers
    // 503 at once, and discovery would wait out every probe's timeout instead of moving on.
    cfg.default_retry = false;
    Ok(kube::Client::try_from(cfg)?)
}

/// A kube error, said plainly.
pub fn explain(e: kube::Error) -> anyhow::Error {
    match e {
        kube::Error::Api(s) if s.code == 403 => anyhow::anyhow!("forbidden: {}", s.message),
        kube::Error::Api(s) if s.code == 404 => anyhow::anyhow!("not found: {}", s.message),
        kube::Error::Api(s) => anyhow::anyhow!("{} ({})", s.message, s.code),
        other => anyhow::anyhow!("{other}"),
    }
}

pub fn now() -> i64 {
    Timestamp::now().as_second()
}

/// `3d`, `5h`, `12m`, `40s`.
pub fn age(secs: i64) -> String {
    let s = secs.max(0);
    match s {
        s if s >= 86400 => format!("{}d", s / 86400),
        s if s >= 3600 => format!("{}h", s / 3600),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// `15m`, `2h`, `1d`, `30s`, or plain seconds.
pub fn parse_duration(s: &str) -> Result<i64> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = num
        .parse()
        .with_context(|| format!("not a duration: {s:?} (like 15m, 2h, 1d)"))?;
    let mult = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "w" => 7 * 86400,
        _ => anyhow::bail!("not a duration: {s:?} (like 15m, 2h, 1d)"),
    };
    Ok(n * mult)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("15m").unwrap(), 900);
        assert_eq!(parse_duration("2h").unwrap(), 7200);
        assert_eq!(parse_duration("30").unwrap(), 30);
        assert!(parse_duration("2x").is_err());
        assert_eq!(age(90061), "1d");
        assert_eq!(age(59), "59s");
    }
}
