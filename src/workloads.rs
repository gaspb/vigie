//! Workloads, pods, events, logs and nodes, with what's wrong with them said up front.

use crate::kube::{age, explain, now};
use anyhow::{Context, Result, bail};
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, StatefulSet};
use k8s_openapi::api::batch::v1::CronJob;
use k8s_openapi::api::core::v1::{Event, Namespace, Node, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, Time};
use kube::api::{Api, DeleteParams, DynamicObject, ListParams, LogParams};
use serde::Serialize;
use serde_json::{Value, json};

fn secs(t: &Option<Time>) -> Option<i64> {
    t.as_ref().map(|t| t.0.as_second())
}

fn api<K>(client: &kube::Client, ns: Option<&str>) -> Api<K>
where
    K: kube::Resource<Scope = k8s_openapi::NamespaceResourceScope>
        + Clone
        + serde::de::DeserializeOwned
        + std::fmt::Debug,
    K::DynamicType: Default,
{
    match ns {
        Some(ns) => Api::namespaced(client.clone(), ns),
        None => Api::all(client.clone()),
    }
}

pub async fn namespaces(client: &kube::Client) -> Result<Vec<String>> {
    let list = Api::<Namespace>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(explain)?;
    Ok(list
        .items
        .into_iter()
        .filter_map(|n| n.metadata.name)
        .collect())
}

#[derive(Serialize, Clone, Debug)]
pub struct Workload {
    pub kind: &'static str,
    pub namespace: String,
    pub name: String,
    pub desired: i32,
    pub ready: i32,
    pub updated: i32,
    pub images: Vec<String>,
    pub age: String,
    /// `app=api,component=web`
    pub selector: Option<String>,
    pub problems: Vec<String>,
}

pub fn selector_string(s: &LabelSelector) -> Option<String> {
    let mut parts: Vec<String> = s
        .match_labels
        .iter()
        .flatten()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    for e in s.match_expressions.iter().flatten() {
        let vals = e.values.clone().unwrap_or_default().join(",");
        parts.push(match e.operator.as_str() {
            "In" => format!("{} in ({vals})", e.key),
            "NotIn" => format!("{} notin ({vals})", e.key),
            "Exists" => e.key.clone(),
            "DoesNotExist" => format!("!{}", e.key),
            _ => continue,
        });
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

fn images(spec: Option<&k8s_openapi::api::core::v1::PodSpec>) -> Vec<String> {
    spec.map(|s| {
        s.containers
            .iter()
            .filter_map(|c| c.image.clone())
            .collect()
    })
    .unwrap_or_default()
}

fn meta_age(m: &kube::api::ObjectMeta) -> String {
    secs(&m.creation_timestamp)
        .map(|t| age(now() - t))
        .unwrap_or_default()
}

fn deployment(d: Deployment) -> Workload {
    let spec = d.spec;
    let st = d.status.unwrap_or_default();
    let desired = spec.replicas.unwrap_or(1);
    let ready = st.available_replicas.unwrap_or(0);
    let mut problems = vec![];
    if ready < desired {
        problems.push(format!("{ready}/{desired} available"));
    }
    for c in st.conditions.iter().flatten() {
        let (t, st) = (
            c.type_.as_deref().unwrap_or(""),
            c.status.as_deref().unwrap_or(""),
        );
        let bad = (t == "Progressing" && st == "False") || (t == "ReplicaFailure" && st == "True");
        if bad {
            problems.push(
                c.message
                    .clone()
                    .unwrap_or_else(|| c.reason.clone().unwrap_or_default()),
            );
        }
    }
    if spec.paused == Some(true) {
        problems.push("rollout paused".into());
    }
    Workload {
        kind: "Deployment",
        age: meta_age(&d.metadata),
        namespace: d.metadata.namespace.unwrap_or_default(),
        name: d.metadata.name.unwrap_or_default(),
        desired,
        ready,
        updated: st.updated_replicas.unwrap_or(0),
        images: images(spec.template.spec.as_ref()),
        selector: selector_string(&spec.selector),
        problems,
    }
}

fn statefulset(s: StatefulSet) -> Workload {
    let spec = s.spec;
    let st = s.status.unwrap_or_default();
    let desired = spec.replicas.unwrap_or(1);
    let ready = st.ready_replicas.unwrap_or(0);
    Workload {
        kind: "StatefulSet",
        age: meta_age(&s.metadata),
        namespace: s.metadata.namespace.unwrap_or_default(),
        name: s.metadata.name.unwrap_or_default(),
        desired,
        ready,
        updated: st.updated_replicas.unwrap_or(0),
        images: images(spec.template.spec.as_ref()),
        selector: selector_string(&spec.selector),
        problems: if ready < desired {
            vec![format!("{ready}/{desired} ready")]
        } else {
            vec![]
        },
    }
}

fn daemonset(d: DaemonSet) -> Workload {
    let spec = d.spec;
    let st = d.status.unwrap_or_default();
    let (desired, ready) = (st.desired_number_scheduled, st.number_ready);
    Workload {
        kind: "DaemonSet",
        age: meta_age(&d.metadata),
        namespace: d.metadata.namespace.unwrap_or_default(),
        name: d.metadata.name.unwrap_or_default(),
        desired,
        ready,
        updated: st.updated_number_scheduled.unwrap_or(0),
        images: images(spec.template.spec.as_ref()),
        selector: selector_string(&spec.selector),
        problems: if ready < desired {
            vec![format!("{ready}/{desired} ready")]
        } else {
            vec![]
        },
    }
}

fn cronjob(c: CronJob) -> Workload {
    let spec = c.spec;
    let st = c.status.unwrap_or_default();
    let mut problems = vec![];
    if spec.suspend == Some(true) {
        problems.push("suspended".into());
    }
    let last_ok = secs(&st.last_successful_time);
    let last_run = secs(&st.last_schedule_time);
    if let (Some(run), ok) = (last_run, last_ok)
        && ok.is_none_or(|ok| ok < run)
        && st.active.as_ref().is_none_or(|a| a.is_empty())
    {
        problems.push(format!("last run {} ago didn't succeed", age(now() - run)));
    }
    Workload {
        kind: "CronJob",
        age: meta_age(&c.metadata),
        namespace: c.metadata.namespace.unwrap_or_default(),
        name: c.metadata.name.unwrap_or_default(),
        desired: 0,
        ready: st.active.map_or(0, |a| a.len() as i32),
        updated: 0,
        images: images(
            spec.job_template
                .spec
                .as_ref()
                .and_then(|j| j.template.spec.as_ref()),
        ),
        selector: None,
        problems,
    }
}

pub async fn workloads(client: &kube::Client, ns: Option<&str>) -> Result<Vec<Workload>> {
    let lp = ListParams::default();
    let (da, sa, dsa, cja) = (
        api::<Deployment>(client, ns),
        api::<StatefulSet>(client, ns),
        api::<DaemonSet>(client, ns),
        api::<CronJob>(client, ns),
    );
    let (d, s, ds, cj) = tokio::join!(da.list(&lp), sa.list(&lp), dsa.list(&lp), cja.list(&lp));
    let mut out: Vec<Workload> = d
        .map_err(explain)?
        .items
        .into_iter()
        .map(deployment)
        .collect();
    out.extend(s.map_err(explain)?.items.into_iter().map(statefulset));
    out.extend(ds.map_err(explain)?.items.into_iter().map(daemonset));
    out.extend(
        cj.map(|l| l.items)
            .unwrap_or_default()
            .into_iter()
            .map(cronjob),
    );
    out.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    Ok(out)
}

pub async fn workload(client: &kube::Client, kind: &str, ns: &str, name: &str) -> Result<Workload> {
    Ok(match kind {
        "Deployment" => deployment(
            Api::namespaced(client.clone(), ns)
                .get(name)
                .await
                .map_err(explain)?,
        ),
        "StatefulSet" => statefulset(
            Api::namespaced(client.clone(), ns)
                .get(name)
                .await
                .map_err(explain)?,
        ),
        "DaemonSet" => daemonset(
            Api::namespaced(client.clone(), ns)
                .get(name)
                .await
                .map_err(explain)?,
        ),
        "CronJob" => cronjob(
            Api::namespaced(client.clone(), ns)
                .get(name)
                .await
                .map_err(explain)?,
        ),
        other => {
            bail!("{other} isn't a workload kind (Deployment, StatefulSet, DaemonSet, CronJob)")
        }
    })
}

/// `deploy/api`, `sts/db`, `Deployment/api` → (Deployment, api).
pub fn parse_kind(s: &str) -> Option<(&'static str, &str)> {
    let (k, name) = s.split_once('/')?;
    let kind = match k.to_lowercase().as_str() {
        "deploy" | "deployment" | "deployments" => "Deployment",
        "sts" | "statefulset" | "statefulsets" => "StatefulSet",
        "ds" | "daemonset" | "daemonsets" => "DaemonSet",
        "cj" | "cronjob" | "cronjobs" => "CronJob",
        "po" | "pod" | "pods" => "Pod",
        _ => return None,
    };
    Some((kind, name))
}

#[derive(Serialize, Clone, Debug)]
pub struct Container {
    pub name: String,
    pub image: String,
    pub ready: bool,
    pub restarts: i32,
    pub state: &'static str,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub last_reason: Option<String>,
    pub last_exit_code: Option<i32>,
    pub last_finished: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct PodInfo {
    pub name: String,
    pub namespace: String,
    /// What `kubectl get pods` would say: Running, CrashLoopBackOff, Pending…
    pub status: String,
    pub ready: String,
    pub restarts: i32,
    pub last_restart: Option<String>,
    pub age: String,
    pub node: Option<String>,
    pub ip: Option<String>,
    pub owner: Option<String>,
    pub containers: Vec<Container>,
    pub problem: Option<String>,
}

pub fn pod_info(p: &Pod) -> PodInfo {
    let st = p.status.clone().unwrap_or_default();
    let spec = p.spec.clone().unwrap_or_default();
    let statuses = st.container_statuses.clone().unwrap_or_default();
    let mut containers = vec![];
    let mut status = st
        .reason
        .clone()
        .unwrap_or_else(|| st.phase.clone().unwrap_or_else(|| "Unknown".into()));
    let mut last_restart: Option<i64> = None;
    // A container killed by a node or runtime restart ends as "Unknown": not the app's doing.
    let mut last_crash: Option<i64> = None;
    for c in &spec.containers {
        let cs = statuses.iter().find(|s| s.name == c.name);
        let state = cs.and_then(|s| s.state.clone()).unwrap_or_default();
        let last = cs
            .and_then(|s| s.last_state.clone())
            .and_then(|l| l.terminated);
        let (kind, reason, message) = if let Some(w) = &state.waiting {
            ("waiting", w.reason.clone(), w.message.clone())
        } else if let Some(t) = &state.terminated {
            ("terminated", t.reason.clone(), t.message.clone())
        } else if state.running.is_some() {
            ("running", None, None)
        } else {
            ("unknown", None, None)
        };
        if let Some(r) = &reason
            && kind != "running"
            && r != "Completed"
        {
            status = r.clone();
        }
        if let Some(t) = last.as_ref().and_then(|l| secs(&l.finished_at)) {
            last_restart = Some(last_restart.map_or(t, |x| x.max(t)));
            if last.as_ref().and_then(|l| l.reason.as_deref()) != Some("Unknown") {
                last_crash = Some(last_crash.map_or(t, |x| x.max(t)));
            }
        }
        containers.push(Container {
            name: c.name.clone(),
            image: c.image.clone().unwrap_or_default(),
            ready: cs.is_some_and(|s| s.ready),
            restarts: cs.map_or(0, |s| s.restart_count),
            state: kind,
            reason,
            message,
            last_reason: last.as_ref().and_then(|l| l.reason.clone()),
            last_exit_code: last.as_ref().map(|l| l.exit_code),
            last_finished: last
                .as_ref()
                .and_then(|l| secs(&l.finished_at))
                .map(|t| age(now() - t)),
        });
    }
    if p.metadata.deletion_timestamp.is_some() {
        status = "Terminating".into();
    }
    let ready = containers.iter().filter(|c| c.ready).count();
    let restarts: i32 = containers.iter().map(|c| c.restarts).sum();
    let created = secs(&p.metadata.creation_timestamp).unwrap_or_else(now);
    let unscheduled = st
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False")
        .and_then(|c| c.message.clone());
    let phase = st.phase.clone().unwrap_or_default();
    let problem = if let Some(m) = unscheduled {
        Some(format!("can't be scheduled: {m}"))
    } else if [
        "CrashLoopBackOff",
        "ImagePullBackOff",
        "ErrImagePull",
        "CreateContainerConfigError",
        "CreateContainerError",
        "InvalidImageName",
        "Error",
        "OOMKilled",
        "Evicted",
        "ContainerStatusUnknown",
        "RunContainerError",
    ]
    .contains(&status.as_str())
    {
        let detail = containers
            .iter()
            .find(|c| c.reason.as_deref() == Some(status.as_str()))
            .and_then(|c| match (&c.message, &c.last_reason) {
                (_, Some(r)) if status == "CrashLoopBackOff" || status == "Error" => Some(format!(
                    "{r}, exit {} ({} restarts)",
                    c.last_exit_code.unwrap_or_default(),
                    c.restarts
                )),
                (Some(m), _) if status.contains("ImagePull") => {
                    Some(format!("{}: {}", c.image, last_words(m)))
                }
                (Some(m), _) => Some(m.clone()),
                (None, Some(r)) => Some(format!(
                    "last exit: {r} ({})",
                    c.last_exit_code.unwrap_or_default()
                )),
                _ => None,
            });
        Some(match detail {
            Some(d) => format!("{status}: {d}"),
            None => status.clone(),
        })
    } else if phase == "Running" && ready < containers.len() && now() - created > 120 {
        Some(format!("{ready}/{} containers ready", containers.len()))
    } else if let Some(t) = last_crash.filter(|t| now() - t < 3600) {
        let c = containers
            .iter()
            .filter(|c| c.last_reason.as_deref().is_some_and(|r| r != "Unknown"))
            .max_by_key(|c| c.restarts);
        Some(format!(
            "restarted {} ago{}",
            age(now() - t),
            c.and_then(|c| c.last_reason.clone())
                .map(|r| format!(" ({r})"))
                .unwrap_or_default()
        ))
    } else if phase == "Pending" && now() - created > 120 {
        Some("pending for ".to_string() + &age(now() - created))
    } else {
        None
    };
    PodInfo {
        name: p.metadata.name.clone().unwrap_or_default(),
        namespace: p.metadata.namespace.clone().unwrap_or_default(),
        status,
        ready: format!("{ready}/{}", containers.len()),
        restarts,
        last_restart: last_restart.map(|t| age(now() - t)),
        age: age(now() - created),
        node: spec.node_name.clone(),
        ip: st.pod_ip.clone(),
        owner: p
            .metadata
            .owner_references
            .iter()
            .flatten()
            .next()
            .map(|o| format!("{}/{}", o.kind, o.name)),
        containers,
        problem,
    }
}

pub async fn pods(
    client: &kube::Client,
    ns: Option<&str>,
    selector: Option<&str>,
) -> Result<Vec<PodInfo>> {
    let mut lp = ListParams::default();
    if let Some(s) = selector {
        lp = lp.labels(s);
    }
    let list = api::<Pod>(client, ns).list(&lp).await.map_err(explain)?;
    let mut out: Vec<PodInfo> = list.items.iter().map(pod_info).collect();
    out.sort_by(|a, b| {
        b.problem
            .is_some()
            .cmp(&a.problem.is_some())
            .then((&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)))
    });
    Ok(out)
}

/// A workload's pods: its selector's (a CronJob's are its jobs' pods).
pub async fn workload_pods(client: &kube::Client, w: &Workload) -> Result<Vec<PodInfo>> {
    match &w.selector {
        Some(s) => pods(client, Some(&w.namespace), Some(s)).await,
        None => {
            let all = pods(client, Some(&w.namespace), None).await?;
            let prefix = format!("Job/{}-", w.name);
            Ok(all
                .into_iter()
                .filter(|p| p.owner.as_deref().is_some_and(|o| o.starts_with(&prefix)))
                .collect())
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct EventInfo {
    pub warning: bool,
    pub reason: String,
    pub message: String,
    pub object: String,
    pub namespace: String,
    pub count: i32,
    pub age: String,
    #[serde(skip)]
    pub at: i64,
}

pub async fn events(
    client: &kube::Client,
    ns: Option<&str>,
    about: Option<&str>,
    since: i64,
) -> Result<Vec<EventInfo>> {
    let list = api::<Event>(client, ns)
        .list(&ListParams::default())
        .await
        .map_err(explain)?;
    let cutoff = now() - since;
    let mut out: Vec<EventInfo> = list
        .items
        .into_iter()
        .filter_map(|e| {
            let at = secs(&e.last_timestamp)
                .or_else(|| e.event_time.as_ref().map(|t| t.0.as_second()))
                .or_else(|| secs(&e.metadata.creation_timestamp))?;
            let name = e.involved_object.name.clone().unwrap_or_default();
            if at < cutoff
                || about.is_some_and(|a| name != a && !name.starts_with(&format!("{a}-")))
            {
                return None;
            }
            Some(EventInfo {
                warning: e.type_.as_deref() == Some("Warning"),
                reason: e.reason.unwrap_or_default(),
                message: quiet(e.message.as_deref().unwrap_or_default()),
                object: format!("{}/{}", e.involved_object.kind.unwrap_or_default(), name),
                namespace: e.metadata.namespace.unwrap_or_default(),
                count: e.count.unwrap_or(1),
                age: age(now() - at),
                at,
            })
        })
        .collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.at));
    let mut seen = std::collections::HashMap::<(String, String, String), usize>::new();
    let mut merged: Vec<EventInfo> = vec![];
    for e in out {
        let key = (e.object.clone(), e.reason.clone(), e.message.clone());
        match seen.get(&key) {
            Some(&i) => merged[i].count += e.count,
            None => {
                seen.insert(key, merged.len());
                merged.push(e);
            }
        }
    }
    Ok(merged)
}

/// The end of a nested error (`…: failed to resolve reference "x": x: not found` → `not found`).
fn last_words(m: &str) -> &str {
    m.rsplit(": ").next().unwrap_or(m).trim()
}

/// An event's message without what changes on every repeat (container ids, pod uids).
fn quiet(m: &str) -> String {
    let is_id = |t: &str| {
        let hex = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_hexdigit());
        let parts: Vec<&str> = t.split('-').collect();
        (t.len() >= 32 && hex(t))
            || (parts.len() == 5
                && parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
                && parts.iter().all(|p| hex(p)))
    };
    let mut out = String::with_capacity(m.len());
    let mut token = String::new();
    for c in m.trim().chars().chain(std::iter::once('\0')) {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            token.push(c);
            continue;
        }
        out.push_str(if is_id(&token) { "…" } else { &token });
        token.clear();
        if c != '\0' {
            out.push(c);
        }
    }
    out.replace(" in pod ", " in ").replace("(…)", "")
}

#[derive(Serialize, Clone, Debug)]
pub struct Line {
    pub ts: String,
    pub pod: String,
    pub container: String,
    pub line: String,
}

/// A log line without terminal colors: real escape sequences (`ESC[2m`), and the ones a
/// structured logger escaped into text (`\x1b[2m`, `\u001b[2m`, `\033[2m`).
pub fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    loop {
        let next = ["\u{1b}[", "\\x1b[", "\\u001b[", "\\033["]
            .iter()
            .filter_map(|p| rest.find(p).map(|i| (i, p.len())))
            .min_by_key(|(i, _)| *i);
        let Some((at, len)) = next else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..at]);
        let after = &rest[at + len..];
        match after.find(|c: char| ('@'..='~').contains(&c)) {
            Some(end)
                if after[..end]
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == ';' || c == '?') =>
            {
                rest = &after[end + 1..]
            }
            _ => {
                out.push_str(&rest[at..at + len]);
                rest = after;
            }
        }
    }
}

fn split_ts(l: &str) -> (&str, &str) {
    l.split_once(' ').unwrap_or(("", l))
}

pub struct LogOpts {
    pub since: Option<i64>,
    pub tail: i64,
    pub previous: bool,
    pub container: Option<String>,
    pub grep: Option<String>,
}

/// Logs of these pods' containers, merged in time order, the last `tail` lines.
pub async fn logs(
    client: &kube::Client,
    ns: &str,
    pods: &[PodInfo],
    o: &LogOpts,
) -> Result<Vec<Line>> {
    let api: Api<Pod> = Api::namespaced(client.clone(), ns);
    let mut jobs = vec![];
    for p in pods {
        for c in &p.containers {
            if o.container.as_ref().is_some_and(|want| *want != c.name) {
                continue;
            }
            let lp = LogParams {
                container: Some(c.name.clone()),
                since_seconds: o.since,
                tail_lines: Some(o.tail),
                timestamps: true,
                previous: o.previous,
                limit_bytes: Some(4 << 20),
                ..Default::default()
            };
            let (api, pod, container) = (api.clone(), p.name.clone(), c.name.clone());
            jobs.push(async move { (pod.clone(), container, api.logs(&pod, &lp).await) });
        }
    }
    let grep = o
        .grep
        .as_deref()
        .map(str::to_lowercase)
        .filter(|g| !g.is_empty());
    let mut out = vec![];
    let mut errors = vec![];
    for (pod, container, r) in futures::future::join_all(jobs).await {
        match r {
            Ok(text) => {
                for l in text.lines() {
                    let (ts, line) = split_ts(l);
                    if grep
                        .as_ref()
                        .is_some_and(|g| !line.to_lowercase().contains(g))
                    {
                        continue;
                    }
                    out.push(Line {
                        ts: ts.into(),
                        pod: pod.clone(),
                        container: container.clone(),
                        line: strip_ansi(line),
                    });
                }
            }
            Err(e) => errors.push(format!("{pod}/{container}: {}", explain(e))),
        }
    }
    if out.is_empty() && !errors.is_empty() {
        bail!("{}", errors.join("; "));
    }
    out.sort_by(|a, b| a.ts.cmp(&b.ts));
    let skip = out.len().saturating_sub(o.tail as usize);
    Ok(out.split_off(skip))
}

pub async fn restart(client: &kube::Client, kind: &str, ns: &str, name: &str) -> Result<()> {
    match kind {
        "Deployment" => Api::<Deployment>::namespaced(client.clone(), ns)
            .restart(name)
            .await
            .map(|_| ()),
        "StatefulSet" => Api::<StatefulSet>::namespaced(client.clone(), ns)
            .restart(name)
            .await
            .map(|_| ()),
        "DaemonSet" => Api::<DaemonSet>::namespaced(client.clone(), ns)
            .restart(name)
            .await
            .map(|_| ()),
        other => bail!("{other} can't be restarted"),
    }
    .map_err(explain)
}

pub async fn delete_pod(client: &kube::Client, ns: &str, name: &str) -> Result<()> {
    Api::<Pod>::namespaced(client.clone(), ns)
        .delete(name, &DeleteParams::default())
        .await
        .map_err(explain)?;
    Ok(())
}

#[derive(Serialize, Clone, Debug)]
pub struct NodeInfo {
    pub name: String,
    pub ready: bool,
    pub roles: Vec<String>,
    pub version: String,
    pub cpu: Option<String>,
    pub memory: Option<String>,
    pub age: String,
    pub problems: Vec<String>,
}

pub async fn nodes(client: &kube::Client) -> Result<Vec<NodeInfo>> {
    let list = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(explain)?;
    Ok(list
        .items
        .into_iter()
        .map(|n| {
            let st = n.status.unwrap_or_default();
            let mut problems = vec![];
            let mut ready = false;
            for c in st.conditions.iter().flatten() {
                if c.type_ == "Ready" {
                    ready = c.status == "True";
                    if !ready {
                        problems.push(format!(
                            "not ready: {}",
                            c.message.clone().unwrap_or_default()
                        ));
                    }
                } else if c.status == "True" {
                    problems.push(c.type_.clone());
                }
            }
            if n.spec.as_ref().and_then(|s| s.unschedulable) == Some(true) {
                problems.push("cordoned".into());
            }
            let labels = n.metadata.labels.clone().unwrap_or_default();
            let alloc = st.allocatable.unwrap_or_default();
            NodeInfo {
                age: meta_age(&n.metadata),
                name: n.metadata.name.unwrap_or_default(),
                ready,
                roles: labels
                    .keys()
                    .filter_map(|k| k.strip_prefix("node-role.kubernetes.io/"))
                    .map(String::from)
                    .collect(),
                version: st.node_info.map(|i| i.kubelet_version).unwrap_or_default(),
                cpu: alloc.get("cpu").map(|q| q.0.clone()),
                memory: alloc.get("memory").map(|q| gib(&q.0)),
                problems,
            }
        })
        .collect())
}

/// A memory quantity (`16473316Ki`, `8Gi`, `17179869184`) in GiB.
fn gib(q: &str) -> String {
    let (num, unit) = q.split_at(q.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(q.len()));
    let scale = match unit {
        "Ki" => 1024f64,
        "Mi" => 1024f64.powi(2),
        "Gi" => 1024f64.powi(3),
        "Ti" => 1024f64.powi(4),
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "" => 1.0,
        _ => return q.to_string(),
    };
    match num.parse::<f64>() {
        Ok(n) => format!("{:.1} GiB", n * scale / 1024f64.powi(3)),
        Err(_) => q.to_string(),
    }
}

/// What needs a look in the whole cluster: nodes, pods and workloads with problems, recent warnings.
pub async fn overview(client: &kube::Client, focus: Option<&[String]>) -> Result<Value> {
    let (nodes, pods, workloads, events) = tokio::join!(
        nodes(client),
        pods(client, None, None),
        workloads(client, None),
        events(client, None, None, 3600),
    );
    let keep = |ns: &str| focus.is_none_or(|f| f.is_empty() || f.iter().any(|x| x == ns));
    let pods = pods?;
    let workloads = workloads?;
    let events = events.unwrap_or_default();
    let bad_pods: Vec<&PodInfo> = pods
        .iter()
        .filter(|p| p.problem.is_some() && keep(&p.namespace))
        .collect();
    let bad_workloads: Vec<&Workload> = workloads
        .iter()
        .filter(|w| !w.problems.is_empty() && keep(&w.namespace))
        .collect();
    let warnings: Vec<&EventInfo> = events
        .iter()
        .filter(|e| e.warning && keep(&e.namespace))
        .take(50)
        .collect();
    let mut by_ns: std::collections::BTreeMap<&str, (usize, usize)> = Default::default();
    for p in &pods {
        let e = by_ns.entry(p.namespace.as_str()).or_default();
        e.0 += 1;
        if p.problem.is_some() {
            e.1 += 1;
        }
    }
    Ok(json!({
        "nodes": nodes.unwrap_or_default(),
        "pods": pods.len(),
        "workloads": workloads.len(),
        "problem_pods": bad_pods,
        "problem_workloads": bad_workloads,
        "warnings": warnings,
        "namespaces": by_ns.into_iter().map(|(ns, (n, bad))| json!({ "name": ns, "pods": n, "problems": bad })).collect::<Vec<_>>(),
    }))
}

/// An object as JSON, without the noise (managed fields, last-applied). Secrets show their keys only.
pub async fn object(
    client: &kube::Client,
    group: &str,
    kind: &str,
    ns: Option<&str>,
    name: &str,
) -> Result<Value> {
    let (version_hint, group) = match group {
        "" | "core" => ("v1", ""),
        g => ("", g),
    };
    let discovery = kube::discovery::Discovery::new(client.clone())
        .filter(&[group])
        .run()
        .await
        .map_err(explain)?;
    let (ar, caps) = discovery
        .groups()
        .flat_map(|g| g.recommended_resources())
        .find(|(ar, _)| {
            ar.kind == kind
                && (version_hint.is_empty() || ar.version == version_hint || !group.is_empty())
        })
        .with_context(|| format!("the API server doesn't know {kind} in {:?}", group))?;
    let api: Api<DynamicObject> = match (caps.scope, ns) {
        (kube::discovery::Scope::Namespaced, Some(ns)) => {
            Api::namespaced_with(client.clone(), ns, &ar)
        }
        _ => Api::all_with(client.clone(), &ar),
    };
    let mut o = serde_json::to_value(api.get(name).await.map_err(explain)?)?;
    if let Some(m) = o["metadata"].as_object_mut() {
        m.remove("managedFields");
        if let Some(a) = m.get_mut("annotations").and_then(|a| a.as_object_mut()) {
            a.remove("kubectl.kubernetes.io/last-applied-configuration");
        }
    }
    if kind == "Secret" {
        for field in ["data", "stringData"] {
            if let Some(d) = o[field].as_object_mut() {
                for v in d.values_mut() {
                    *v = json!("…");
                }
            }
        }
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiets_event_messages() {
        assert_eq!(
            quiet(
                "failed to generate container \"9a0eec1bb5ea5c70416ee6a45d61f5c91f59ebdeec07eddb32dc8ff46b2db99b\" spec"
            ),
            "failed to generate container \"…\" spec"
        );
        assert_eq!(
            quiet(
                "Back-off restarting failed container api in pod api-58d5c57859-bzrc5_payments(f90d6e50-7472-4a88-8782-5a8fe1305aaa)"
            ),
            "Back-off restarting failed container api in api-58d5c57859-bzrc5_payments"
        );
    }

    #[test]
    fn a_node_restart_is_not_a_problem() {
        let recent = k8s_openapi::jiff::Timestamp::from_second(now() - 120)
            .unwrap()
            .to_string();
        let pod = |reason: &str| -> Pod {
            serde_json::from_value(json!({
                "metadata": { "name": "api-1", "creationTimestamp": "2026-01-01T00:00:00Z" },
                "spec": { "containers": [{ "name": "api" }] },
                "status": { "phase": "Running", "containerStatuses": [{
                    "name": "api", "image": "", "imageID": "", "ready": true, "restartCount": 1,
                    "state": { "running": {} },
                    "lastState": { "terminated": { "exitCode": 255, "reason": reason, "finishedAt": recent } }
                }] }
            }))
            .unwrap()
        };
        assert_eq!(pod_info(&pod("Unknown")).problem, None);
        assert_eq!(pod_info(&pod("Unknown")).restarts, 1);
        assert!(
            pod_info(&pod("OOMKilled"))
                .problem
                .unwrap()
                .contains("OOMKilled")
        );
    }

    #[test]
    fn image_pull_errors_say_which_image_and_why() {
        let p: Pod = serde_json::from_value(json!({
            "metadata": { "name": "web-1" },
            "spec": { "containers": [{ "name": "web", "image": "ghcr.io/acme/web:0.4.2" }] },
            "status": { "phase": "Pending", "containerStatuses": [{
                "name": "web", "image": "", "imageID": "", "ready": false, "restartCount": 0,
                "state": { "waiting": { "reason": "ImagePullBackOff", "message": "Back-off pulling image \"ghcr.io/acme/web:0.4.2\": ErrImagePull: rpc error: code = NotFound desc = failed to resolve reference \"ghcr.io/acme/web:0.4.2\": ghcr.io/acme/web:0.4.2: not found" } }
            }] }
        }))
        .unwrap();
        assert_eq!(
            pod_info(&p).problem.unwrap(),
            "ImagePullBackOff: ghcr.io/acme/web:0.4.2: not found"
        );
    }

    #[test]
    fn memory_in_gib() {
        assert_eq!(gib("16473316Ki"), "15.7 GiB");
        assert_eq!(gib("8Gi"), "8.0 GiB");
        assert_eq!(gib("weird"), "weird");
    }

    #[test]
    fn strips_terminal_colors() {
        assert_eq!(
            strip_ansi("\u{1b}[2m2026-11-30\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m ok"),
            "2026-11-30  INFO ok"
        );
        assert_eq!(
            strip_ansi(r"at \x1b[3m/opt/src/errors.rs:95\x1b[23m"),
            "at /opt/src/errors.rs:95"
        );
        assert_eq!(
            strip_ansi(r"\u001b[1mRecord not found\u001b[22m"),
            "Record not found"
        );
        assert_eq!(
            strip_ansi("price [10m] and \\x1b alone"),
            "price [10m] and \\x1b alone"
        );
    }

    #[test]
    fn kinds() {
        assert_eq!(parse_kind("deploy/api"), Some(("Deployment", "api")));
        assert_eq!(parse_kind("sts/db"), Some(("StatefulSet", "db")));
        assert_eq!(parse_kind("api"), None);
    }

    #[test]
    fn crashloop_is_a_problem() {
        let p: Pod = serde_json::from_value(json!({
            "metadata": { "name": "api-6d4cf56db6-x2k4p", "namespace": "api", "creationTimestamp": "2026-01-01T00:00:00Z" },
            "spec": { "containers": [{ "name": "api", "image": "acme/api:1" }] },
            "status": {
                "phase": "Running",
                "containerStatuses": [{
                    "name": "api", "image": "acme/api:1", "imageID": "", "ready": false, "restartCount": 7,
                    "state": { "waiting": { "reason": "CrashLoopBackOff", "message": "back-off 5m0s restarting failed container" } },
                    "lastState": { "terminated": { "exitCode": 1, "reason": "Error", "finishedAt": "2026-01-01T00:10:00Z" } }
                }]
            }
        }))
        .unwrap();
        let i = pod_info(&p);
        assert_eq!(i.status, "CrashLoopBackOff");
        assert_eq!(i.ready, "0/1");
        assert_eq!(
            i.problem.unwrap(),
            "CrashLoopBackOff: Error, exit 1 (7 restarts)"
        );
        assert_eq!(i.containers[0].last_exit_code, Some(1));
    }
}
