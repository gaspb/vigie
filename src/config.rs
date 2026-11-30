//! `~/.config/vigie/vigie.toml`: the clusters you added, and what discovery found in each.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Config {
    /// The cluster commands use when there are several and none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default)]
    pub alerts: Alerts,
    #[serde(default, rename = "cluster")]
    pub clusters: BTreeMap<String, Cluster>,
}

/// What raises an alert in herdr (a toast, the sound, the Dock badge) when it starts going wrong.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Alerts {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Clusters of these stages alert; this repo's apps alert on any stage.
    #[serde(default = "alert_stages")]
    pub stages: Vec<String>,
    /// Stages whose alerts also play herdr's sound.
    #[serde(default = "sound_stages")]
    pub sound: Vec<String>,
    /// Firing Prometheus alerts, from this severity up (info, warning, critical).
    #[serde(default = "yes")]
    pub prometheus: bool,
    #[serde(default = "warning")]
    pub severity: String,
    /// An app with auto-sync that stays out of sync.
    #[serde(default = "yes")]
    pub out_of_sync: bool,
    /// Say so when an alert's problem is gone.
    #[serde(default = "yes")]
    pub resolved: bool,
    /// Never alert about these: `namespace/name`, `name`, an alert name; `*` ends a prefix.
    #[serde(default)]
    pub mute: Vec<String>,
}

fn yes() -> bool {
    true
}
fn warning() -> String {
    "warning".into()
}
fn alert_stages() -> Vec<String> {
    ["stg", "staging", "preprod", "prod", "production"]
        .map(String::from)
        .to_vec()
}
fn sound_stages() -> Vec<String> {
    ["prod", "production"].map(String::from).to_vec()
}

impl Default for Alerts {
    fn default() -> Self {
        Alerts {
            enabled: true,
            stages: alert_stages(),
            sound: sound_stages(),
            prometheus: true,
            severity: warning(),
            out_of_sync: true,
            resolved: true,
            mute: vec![],
        }
    }
}

impl Alerts {
    pub fn muted(&self, candidates: &[&str]) -> bool {
        self.mute.iter().any(|m| {
            candidates.iter().any(|c| match m.strip_suffix('*') {
                Some(prefix) => c.starts_with(prefix),
                None => c == m,
            })
        })
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Cluster {
    /// The kubeconfig context.
    pub context: String,
    #[serde(default = "default_stage")]
    pub stage: String,
    /// Another kubeconfig than `$KUBECONFIG` / `~/.kube/config`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubeconfig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argocd: Option<Argo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<Endpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<Endpoint>,
    /// Grafana, when found or set; its token is kept apart (`vigie grafana-connect`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grafana: Option<Endpoint>,
    /// `false` keeps this cluster out of alerts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alerts: Option<bool>,
    /// When discovery last ran (unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered: Option<u64>,
}

fn default_stage() -> String {
    "prod".into()
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Argo {
    /// Where Applications live (usually `argocd`).
    pub namespaces: Vec<String>,
}

/// A Prometheus-compatible or log backend, reached through the API server's service proxy
/// (`service`), or directly (`url`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Endpoint {
    /// prometheus, victoriametrics, thanos, mimir · loki, victorialogs
    pub kind: String,
    /// `namespace/name:port`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Prefix before the API paths (`/select/0/prometheus` for vmselect, `/prometheus` for Mimir).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub https: bool,
    /// Always through a port-forward to one of its pods: the API server can't reach it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forward: bool,
    /// Loki's names for the namespace and pod labels, when they aren't `namespace` and `pod`
    /// (`k8s_namespace_name` and `k8s_pod_name` when OpenTelemetry ships the logs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<[String; 2]>,
}

impl Endpoint {
    /// The namespace and pod label names in Loki.
    pub fn log_labels(&self) -> (&str, &str) {
        match &self.labels {
            Some([ns, pod]) => (ns, pod),
            None => ("namespace", "pod"),
        }
    }

    pub fn describe(&self) -> String {
        let at = self
            .url
            .clone()
            .or_else(|| self.service.clone())
            .unwrap_or_default();
        format!("{} · {at}{}", self.kind, self.path)
    }
}

pub const SAFE_STAGES: &[&str] = &["local", "dev", "test"];

impl Cluster {
    pub fn prod(&self) -> bool {
        matches!(self.stage.as_str(), "prod" | "production")
    }
    pub fn safe(&self) -> bool {
        SAFE_STAGES.contains(&self.stage.as_str())
    }
}

/// A stage guessed from a context's name: `local` for kind, minikube, Docker Desktop…
pub fn guess_stage(name: &str) -> &'static str {
    let n = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    if has(&[
        "kind-",
        "minikube",
        "docker-desktop",
        "k3d-",
        "orbstack",
        "rancher-desktop",
        "colima",
        "local",
        "microk8s",
    ]) {
        "local"
    } else if has(&["prod", "prd", "live"]) {
        "prod"
    } else if has(&["stag", "stg", "preprod", "uat"]) {
        "stg"
    } else if has(&["dev", "sandbox"]) {
        "dev"
    } else if has(&["test", "qa"]) {
        "test"
    } else {
        "prod"
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("VIGIE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| herdr_kit::scope::config_home().join("vigie"))
}

pub fn path() -> PathBuf {
    home().join("vigie.toml")
}

pub fn load() -> Result<Config> {
    let p = path();
    match std::fs::read_to_string(&p) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("cannot read {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", p.display())),
    }
}

pub fn save(c: &Config) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = home();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let text = format!(
        "# Clusters for vigie: `vigie add <name>`, `vigie discover <name>`. Edit freely.\n\n{}",
        toml::to_string_pretty(c)?
    );
    herdr_kit::herdr::write_atomic(&path(), &text)
}

impl Config {
    /// The named cluster, or the only / default one.
    pub fn pick(&self, name: Option<&str>) -> Result<(String, Cluster)> {
        let name = match name
            .map(String::from)
            .or_else(|| std::env::var("VIGIE_CLUSTER").ok())
        {
            Some(n) => n,
            None if self.clusters.len() == 1 => self.clusters.keys().next().unwrap().clone(),
            None => match &self.default {
                Some(d) => d.clone(),
                None if self.clusters.is_empty() => {
                    bail!(
                        "no cluster yet: `vigie contexts` lists your kubeconfig's, `vigie add <name>` adds one"
                    )
                }
                None => bail!(
                    "several clusters ({}): pick one with -c <name>, or set `default = \"…\"` in {}",
                    self.clusters.keys().cloned().collect::<Vec<_>>().join(", "),
                    path().display()
                ),
            },
        };
        match self.clusters.get(&name) {
            Some(c) => Ok((name, c.clone())),
            None => bail!(
                "no cluster named {name} (have: {}); `vigie add {name}` adds it",
                if self.clusters.is_empty() {
                    "none".into()
                } else {
                    self.clusters.keys().cloned().collect::<Vec<_>>().join(", ")
                }
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_from_context_names() {
        assert_eq!(guess_stage("kind-vigie"), "local");
        assert_eq!(
            guess_stage("arn:aws:eks:eu-west-1:1:cluster/prod-main"),
            "prod"
        );
        assert_eq!(guess_stage("gke_acme_europe-west1_staging"), "stg");
        assert_eq!(guess_stage("dev-cluster"), "dev");
        assert_eq!(guess_stage("mystery"), "prod");
    }

    #[test]
    fn round_trips() {
        let mut c = Config::default();
        c.clusters.insert(
            "stg".into(),
            Cluster {
                context: "gke_stg".into(),
                stage: "stg".into(),
                metrics: Some(Endpoint {
                    kind: "prometheus".into(),
                    service: Some("monitoring/prometheus-operated:9090".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.alerts, Alerts::default());
        let partial: Config =
            toml::from_str("[alerts]\nsound = []\nmute = [\"kube-system/*\"]\n").unwrap();
        assert!(partial.alerts.enabled && partial.alerts.sound.is_empty());
        assert!(
            partial.alerts.muted(&["kube-system/coredns"])
                && !partial.alerts.muted(&["api/coredns"])
        );
        assert_eq!(back.clusters["stg"].metrics, c.clusters["stg"].metrics);
        assert_eq!(back.pick(None).unwrap().0, "stg");
    }
}
