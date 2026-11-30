//! Argo CD Applications, read and nudged through the Kubernetes API (they're custom resources):
//! no Argo CD token or server URL needed.

use crate::repo::{self, Repo};
use anyhow::{Context, Result};
use kube::api::{
    Api, ApiResource, DynamicObject, GroupVersionKind, ListParams, Patch, PatchParams,
};
use serde::Serialize;
use serde_json::{Value, json};

pub fn resource() -> ApiResource {
    ApiResource::from_gvk(&GroupVersionKind::gvk(
        "argoproj.io",
        "v1alpha1",
        "Application",
    ))
}

#[derive(Serialize, Clone, Debug)]
pub struct App {
    pub name: String,
    pub namespace: String,
    pub project: String,
    pub sources: Vec<String>,
    pub path: Option<String>,
    pub target_revision: Option<String>,
    pub revision: Option<String>,
    pub destination: Option<String>,
    pub sync: String,
    pub health: String,
    pub health_message: Option<String>,
    pub auto_sync: bool,
    pub operation: Option<Value>,
    pub conditions: Vec<Value>,
    pub images: Vec<String>,
    pub unhealthy: usize,
    pub out_of_sync: usize,
    pub reconciled_at: Option<String>,
    /// Why it's this repo's (source, image, name), when it is.
    pub ours: Option<&'static str>,
}

fn s(v: &Value) -> Option<String> {
    v.as_str().map(String::from)
}

pub fn summarize(o: &DynamicObject, here: Option<&Repo>) -> App {
    let d = &o.data;
    let spec = &d["spec"];
    let st = &d["status"];
    let mut srcs: Vec<&Value> = spec["sources"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    if spec["source"].is_object() {
        srcs.insert(0, &spec["source"]);
    }
    let sources: Vec<String> = srcs.iter().filter_map(|x| s(&x["repoURL"])).collect();
    let images: Vec<String> = st["summary"]["images"]
        .as_array()
        .map(|a| a.iter().filter_map(s).collect())
        .unwrap_or_default();
    let resources = st["resources"].as_array().cloned().unwrap_or_default();
    let name = o.metadata.name.clone().unwrap_or_default();
    let ours = here.and_then(|r| repo::matches(r, &name, &sources, &images));
    let op = &st["operationState"];
    App {
        namespace: o.metadata.namespace.clone().unwrap_or_default(),
        project: s(&spec["project"]).unwrap_or_else(|| "default".into()),
        path: srcs
            .first()
            .and_then(|x| s(&x["path"]).or_else(|| s(&x["chart"]))),
        target_revision: srcs.first().and_then(|x| s(&x["targetRevision"])),
        revision: s(&st["sync"]["revision"]).or_else(|| st["sync"]["revisions"].get(0).and_then(s)),
        destination: s(&spec["destination"]["namespace"]),
        sync: s(&st["sync"]["status"]).unwrap_or_else(|| "Unknown".into()),
        health: s(&st["health"]["status"]).unwrap_or_else(|| "Unknown".into()),
        health_message: s(&st["health"]["message"]),
        auto_sync: spec["syncPolicy"]["automated"].is_object(),
        operation: op.is_object().then(|| {
            json!({
                "phase": op["phase"], "message": op["message"], "started": op["startedAt"],
                "finished": op["finishedAt"], "revision": op["syncResult"]["revision"],
            })
        }),
        conditions: st["conditions"].as_array().cloned().unwrap_or_default(),
        unhealthy: resources
            .iter()
            .filter(|r| {
                r["health"]["status"]
                    .as_str()
                    .is_some_and(|h| !["Healthy", "Suspended"].contains(&h))
            })
            .count(),
        out_of_sync: resources
            .iter()
            .filter(|r| r["status"] == "OutOfSync")
            .count(),
        reconciled_at: s(&st["reconciledAt"]),
        name,
        sources,
        images,
        ours,
    }
}

pub async fn list(client: &kube::Client, here: Option<&Repo>) -> Result<Vec<App>> {
    let api: Api<DynamicObject> = Api::all_with(client.clone(), &resource());
    let items = api
        .list(&ListParams::default())
        .await
        .map_err(crate::kube::explain)?
        .items;
    let mut apps: Vec<App> = items.iter().map(|o| summarize(o, here)).collect();
    apps.sort_by(|a, b| {
        b.ours
            .is_some()
            .cmp(&a.ours.is_some())
            .then(a.name.cmp(&b.name))
    });
    Ok(apps)
}

/// An app by name (`ns/name` when the name alone is ambiguous).
pub async fn find(client: &kube::Client, wanted: &str) -> Result<(String, String)> {
    if let Some((ns, name)) = wanted.split_once('/') {
        return Ok((ns.into(), name.into()));
    }
    let apps = list(client, None).await?;
    let hits: Vec<_> = apps.iter().filter(|a| a.name == wanted).collect();
    match hits.as_slice() {
        [a] => Ok((a.namespace.clone(), a.name.clone())),
        [] => {
            let close: Vec<_> = apps
                .iter()
                .filter(|a| a.name.contains(wanted))
                .map(|a| a.name.as_str())
                .collect();
            anyhow::bail!(
                "no Argo CD app named {wanted}{}",
                if close.is_empty() {
                    String::new()
                } else {
                    format!(" (did you mean {}?)", close.join(", "))
                }
            )
        }
        many => anyhow::bail!(
            "several apps named {wanted}: {}",
            many.iter()
                .map(|a| format!("{}/{}", a.namespace, a.name))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub async fn get(
    client: &kube::Client,
    ns: &str,
    name: &str,
    here: Option<&Repo>,
) -> Result<Value> {
    let api: Api<DynamicObject> = Api::namespaced_with(client.clone(), ns, &resource());
    let o = api.get(name).await.map_err(crate::kube::explain)?;
    let st = &o.data["status"];
    let resources: Vec<Value> = st["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            json!({
                "group": r["group"], "kind": r["kind"], "namespace": r["namespace"], "name": r["name"],
                "status": r["status"], "health": r["health"]["status"], "message": r["health"]["message"],
            })
        })
        .collect();
    let mut history: Vec<Value> = st["history"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| json!({ "id": h["id"], "revision": h["revision"], "deployed_at": h["deployedAt"], "started_at": h["deployStartedAt"] }))
        .collect();
    history.reverse();
    let failed: Vec<Value> = st["operationState"]["syncResult"]["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["status"] != "Synced" && r["status"] != "Pruned")
        .map(|r| json!({ "kind": r["kind"], "name": r["name"], "status": r["status"], "message": r["message"] }))
        .collect();
    Ok(json!({
        "app": summarize(&o, here),
        "resources": resources,
        "history": history,
        "failed_resources": failed,
    }))
}

/// Asks Argo CD to compare again with git (`hard` also regenerates the manifests).
pub async fn refresh(client: &kube::Client, ns: &str, name: &str, hard: bool) -> Result<()> {
    let api: Api<DynamicObject> = Api::namespaced_with(client.clone(), ns, &resource());
    let patch = json!({ "metadata": { "annotations": { "argocd.argoproj.io/refresh": if hard { "hard" } else { "normal" } } } });
    api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .map_err(crate::kube::explain)?;
    Ok(())
}

/// Starts a sync to the app's target revision, as the Argo CD UI does.
pub async fn sync(client: &kube::Client, ns: &str, name: &str, prune: bool) -> Result<()> {
    let api: Api<DynamicObject> = Api::namespaced_with(client.clone(), ns, &resource());
    let o = api.get(name).await.map_err(crate::kube::explain)?;
    if o.data["operation"].is_object() && o.data["status"]["operationState"]["phase"] == "Running" {
        anyhow::bail!("{name} is already syncing");
    }
    let spec = &o.data["spec"];
    let mut sync = json!({ "prune": prune, "syncStrategy": { "hook": {} } });
    if let Some(sources) = spec["sources"].as_array() {
        sync["revisions"] = sources
            .iter()
            .map(|x| x["targetRevision"].as_str().unwrap_or("HEAD"))
            .collect();
    } else {
        sync["revision"] = json!(spec["source"]["targetRevision"].as_str().unwrap_or("HEAD"));
    }
    if spec["syncPolicy"]["syncOptions"].is_array() {
        sync["syncOptions"] = spec["syncPolicy"]["syncOptions"].clone();
    }
    let patch = json!({
        "operation": {
            "initiatedBy": { "username": "vigie" },
            "info": [{ "name": "Reason", "value": "Sync from vigie" }],
            "sync": sync,
        }
    });
    api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .map_err(crate::kube::explain)
        .with_context(|| format!("cannot start a sync of {name}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_an_application() {
        let o: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": { "name": "api", "namespace": "argocd" },
            "spec": {
                "project": "default",
                "source": { "repoURL": "https://github.com/acme/deploy", "path": "apps/api", "targetRevision": "main" },
                "destination": { "namespace": "api" },
                "syncPolicy": { "automated": { "prune": true } }
            },
            "status": {
                "sync": { "status": "OutOfSync", "revision": "abc123" },
                "health": { "status": "Degraded" },
                "summary": { "images": ["ghcr.io/acme/api:1.4.2"] },
                "resources": [
                    { "kind": "Deployment", "name": "api", "status": "Synced", "health": { "status": "Degraded" } },
                    { "kind": "Service", "name": "api", "status": "OutOfSync", "health": { "status": "Healthy" } }
                ]
            }
        }))
        .unwrap();
        let here = Repo {
            remote: Some("github.com/acme/api".into()),
            name: "api".into(),
        };
        let a = summarize(&o, Some(&here));
        assert_eq!(
            (a.sync.as_str(), a.health.as_str()),
            ("OutOfSync", "Degraded")
        );
        assert_eq!((a.unhealthy, a.out_of_sync), (1, 1));
        assert_eq!(a.ours, Some("image"));
        assert!(a.auto_sync);
        assert_eq!(a.path.as_deref(), Some("apps/api"));
    }
}
