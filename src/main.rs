mod alerts;
mod argo;
mod config;
mod dashboards;
mod deploy;
mod discover;
mod forward;
mod grafana;
mod kube;
mod obs;
mod panel;
mod repo;
mod serve;
mod update;
mod why;
mod workloads;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(
    name = "vigie",
    version,
    about = "Your Kubernetes clusters, Argo CD apps, metrics and logs: for you in herdr, for your agents in the terminal"
)]
struct Cli {
    /// The cluster (as named with `vigie add`); defaults to the only one, or `default` in the file.
    #[arg(short, long, global = true, env = "VIGIE_CLUSTER")]
    cluster: Option<String>,
    /// Print JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Print a guide for agents.
    #[arg(long)]
    skill: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Your kubeconfig's contexts (✓ = added).
    Contexts,
    /// Add a cluster: its kubeconfig context, then discovery (Argo CD, metrics, logs).
    Add {
        name: String,
        /// The context (default: the one named like NAME, or containing it).
        #[arg(long)]
        context: Option<String>,
        /// local, dev, test, stg, prod… (default: guessed from the context's name). Actions on prod need its name typed.
        #[arg(long)]
        stage: Option<String>,
        #[arg(long)]
        kubeconfig: Option<String>,
    },
    /// Remove a cluster.
    Rm { name: String },
    /// Look again for Argo CD, metrics and logs in a cluster.
    Discover {
        name: Option<String>,
        /// A Prometheus-compatible URL to use for metrics (an ingress, a VPN address…). Checked, then kept over what discovery finds.
        #[arg(long)]
        metrics_url: Option<String>,
        /// A Loki or VictoriaLogs URL to use for logs. Checked, then kept over what discovery finds.
        #[arg(long)]
        logs_url: Option<String>,
    },
    /// The clusters you added, and what they have.
    Ls,
    /// What needs a look: problem pods and workloads, recent warnings, apps not synced or healthy.
    Status {
        /// Only these namespaces (comma-separated).
        #[arg(short, long)]
        namespace: Option<String>,
    },
    /// Argo CD apps; this repo's first (by git remote, image or name).
    Apps {
        /// Only this repo's.
        #[arg(long)]
        mine: bool,
    },
    /// One Argo CD app: status, resources, history.
    App { name: String },
    /// Deployments, StatefulSets, DaemonSets and CronJobs.
    Workloads {
        #[arg(short, long)]
        namespace: Option<String>,
    },
    /// Pods (problems first).
    Pods {
        #[arg(short, long)]
        namespace: Option<String>,
        /// A label selector, like app=api.
        #[arg(short = 'l', long)]
        selector: Option<String>,
    },
    /// Logs of a pod, a workload (deploy/api) or an app's workloads, merged in time order.
    Logs {
        /// pod name, kind/name (deploy/api, sts/db) or an Argo CD app.
        target: String,
        #[arg(short, long)]
        namespace: Option<String>,
        /// Like 15m, 2h.
        #[arg(long)]
        since: Option<String>,
        #[arg(long, default_value_t = 200)]
        tail: i64,
        /// Only lines containing this (case-insensitive).
        #[arg(long)]
        grep: Option<String>,
        /// The container's logs from before its last restart.
        #[arg(short, long)]
        previous: bool,
        #[arg(long)]
        container: Option<String>,
        /// From the log backend (Loki, VictoriaLogs) instead of the pods: history, and pods gone.
        #[arg(long)]
        history: bool,
    },
    /// Recent events (warnings only with -w).
    Events {
        #[arg(short, long)]
        namespace: Option<String>,
        /// About this object (and what's named after it: its pods).
        #[arg(long)]
        name: Option<String>,
        #[arg(short, long)]
        warnings: bool,
        #[arg(long, default_value = "1h")]
        since: String,
    },
    /// A PromQL query: the last value of each series, or the points with --json.
    Promql {
        query: String,
        #[arg(long, default_value = "1h")]
        since: String,
    },
    /// A LogQL (Loki) or LogsQL (VictoriaLogs) query, newest last.
    Logql {
        query: String,
        #[arg(long, default_value = "1h")]
        since: String,
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// What's wrong with an app or a workload (deploy/api -n ns): status, failing pods, their last logs, warnings.
    Why {
        target: String,
        #[arg(short, long)]
        namespace: Option<String>,
    },
    /// What alerts in herdr right now (by `[alerts]` in the config): problems that started, firing Prometheus alerts.
    Alerts,
    /// The cluster's Grafana dashboards (from ConfigMaps labelled grafana_dashboard, or grafana-operator).
    Dashboards {
        /// Only those about a workload or a pod.
        #[arg(long)]
        workloads: bool,
    },
    /// A Grafana dashboard's panels, for a workload (deploy/api -n ns) or a namespace: the last value of each series.
    Dashboard {
        /// Its title (or part of it), uid or id.
        name: String,
        /// The workload its variables are filled for: deploy/api, sts/db.
        #[arg(long = "for")]
        target: Option<String>,
        #[arg(short, long)]
        namespace: Option<String>,
        #[arg(long, default_value = "1h")]
        since: String,
    },
    /// Ask Argo CD to compare an app with git again.
    Refresh {
        app: String,
        #[arg(long)]
        hard: bool,
    },
    /// Sync an Argo CD app. On prod, --confirm <cluster> (only when the user asked for it).
    Sync {
        app: String,
        #[arg(long)]
        prune: bool,
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Restart a workload's pods (rollout restart). On prod, --confirm <cluster>.
    Restart {
        target: String,
        #[arg(short, long)]
        namespace: String,
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Connect vigie to the cluster's Grafana: all its dashboards, every panel run by Grafana.
    /// Makes a Viewer service account `vigie` and a token with Grafana's admin login, read from the
    /// cluster (or asked for); on prod, --confirm <cluster>. `--token-stdin` takes a token instead.
    GrafanaConnect {
        name: Option<String>,
        /// Grafana's URL, when it isn't found in the cluster (or to reach it another way).
        #[arg(long)]
        url: Option<String>,
        /// A token you made (a Viewer service account's), read from stdin.
        #[arg(long)]
        token_stdin: bool,
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Forget the cluster's Grafana token (dashboards come from the cluster's ConfigMaps again).
    GrafanaForget { name: Option<String> },
    /// Follow a commit to the cluster: pushed, built (CI, through gh), deployed by Argo CD, rolled out,
    /// settled. Exits 0 once it runs and stayed healthy, 1 when it failed, 2 at the timeout.
    Watch {
        /// The commit (default: HEAD of the repo you're in).
        #[arg(default_value = "HEAD")]
        rev: String,
        /// How long its pods must stay healthy after the rollout.
        #[arg(long, default_value = "2m")]
        settle: String,
        /// Give up after this long.
        #[arg(long, default_value = "30m")]
        timeout: String,
        /// Where it is now, then exit.
        #[arg(long)]
        once: bool,
    },
    /// The engine behind the herdr panel.
    Serve {
        /// Start it in the background if it isn't running; print {url, token}.
        #[arg(long)]
        ensure: bool,
        #[arg(long)]
        stop: bool,
    },
    /// Install the herdr panel and vigie's name and icon in herdr.
    Setup { what: String },
    /// Where the config file is.
    Path,
    /// Update vigie (the panel and the engine follow).
    Update,
}

fn main() {
    let cli = Cli::parse();
    if !matches!(cli.cmd, Some(Cmd::Serve { .. })) {
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    if let Err(e) = run(cli) {
        eprintln!("vigie: {e:#}");
        std::process::exit(1);
    }
}

fn print_json(v: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// Columns, padded; the last one isn't.
fn table(rows: &[Vec<String>]) {
    let n = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..n)
        .map(|i| {
            rows.iter()
                .filter_map(|r| r.get(i))
                .map(|c| c.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for r in rows {
        let line: Vec<String> = r
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if i + 1 == r.len() {
                    c.clone()
                } else {
                    format!("{c:<w$}", w = widths[i])
                }
            })
            .collect();
        println!("{}", line.join("  ").trim_end());
    }
}

fn run(cli: Cli) -> Result<()> {
    if cli.skill {
        print!("{}", include_str!("skill.md"));
        return Ok(());
    }
    let Some(cmd) = cli.cmd else {
        let cfg = config::load()?;
        if cfg.clusters.is_empty() {
            println!(
                "No cluster yet. `vigie contexts` lists your kubeconfig's; `vigie add <name>` adds one."
            );
            return Ok(());
        }
        return run(Cli {
            cmd: Some(Cmd::Status { namespace: None }),
            ..cli
        });
    };
    match cmd {
        Cmd::Serve { ensure, stop } => {
            if stop {
                println!(
                    "{}",
                    if serve::stop() {
                        "stopped"
                    } else {
                        "not running"
                    }
                );
                Ok(())
            } else if ensure {
                serve::ensure()
            } else {
                serve::run()
            }
        }
        Cmd::Setup { what } => match what.as_str() {
            "herdr" => panel::setup(),
            other => bail!("vigie setup {other}: only `herdr` is known"),
        },
        Cmd::Path => {
            println!("{}", config::path().display());
            Ok(())
        }
        Cmd::Update => update::run(),
        Cmd::Contexts => {
            let cfg = config::load()?;
            let list = kube::contexts(None)?;
            if cli.json {
                return print_json(&list);
            }
            let mut rows = vec![vec![
                "".into(),
                "CONTEXT".into(),
                "ADDED AS".into(),
                "SERVER".into(),
            ]];
            for c in list {
                let added = cfg
                    .clusters
                    .iter()
                    .find(|(_, x)| x.context == c.name)
                    .map(|(n, _)| n.clone());
                rows.push(vec![
                    if added.is_some() {
                        "✓".into()
                    } else if c.current {
                        "*".into()
                    } else {
                        "".into()
                    },
                    c.name,
                    added.unwrap_or_default(),
                    c.server.unwrap_or_default(),
                ]);
            }
            table(&rows);
            Ok(())
        }
        other => tokio::runtime::Runtime::new()?.block_on(run_async(other, cli.cluster, cli.json)),
    }
}

async fn client(cluster: Option<&str>) -> Result<(String, config::Cluster, ::kube::Client)> {
    let cfg = config::load()?;
    let (name, c) = cfg.pick(cluster)?;
    let client = kube::client(&c).await?;
    Ok((name, c, client))
}

fn health_mark(s: &str) -> &'static str {
    match s {
        "Healthy" | "Synced" | "Running" | "Succeeded" => "✓",
        "Progressing" | "Pending" | "OutOfSync" | "Suspended" => "~",
        _ => "✗",
    }
}

/// Revokes in Grafana the tokens this machine made for the cluster, when it can (best effort,
/// 15s at most); what to tell.
async fn revoke_grafana(name: &str) -> String {
    let Some(ep) = config::load()
        .ok()
        .and_then(|cfg| cfg.clusters.get(name)?.grafana.clone())
    else {
        return String::new();
    };
    if grafana::token(name).is_none() {
        return String::new();
    }
    let done = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let (_, _, client) = client(Some(name)).await?;
        grafana::revoke(&client, &ep, name).await
    })
    .await;
    match done {
        Ok(Ok(n)) if n > 0 => " (its Grafana token revoked)".into(),
        Ok(Ok(_)) => String::new(),
        Ok(Err(e)) => format!(" (its Grafana token stays valid in Grafana: {e:#})"),
        Err(_) => " (its Grafana token stays valid in Grafana: no answer)".into(),
    }
}

/// A line typed without echo (a password), when there's a terminal.
fn read_hidden(prompt: &str) -> Result<String> {
    use std::io::{BufRead, IsTerminal, Write};
    let stdin = std::io::stdin();
    anyhow::ensure!(stdin.is_terminal(), "no terminal to ask on");
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let fd = libc::STDIN_FILENO;
    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    let saved = unsafe { libc::tcgetattr(fd, &mut term) } == 0;
    if saved {
        let mut quiet = term;
        quiet.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) };
    }
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    if saved {
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &term) };
    }
    eprintln!();
    read?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn guard(name: &str, c: &config::Cluster, confirm: Option<&str>) -> Result<()> {
    if c.prod() && confirm != Some(name) {
        bail!("{name} is prod: add --confirm {name} (only if the user asked for this)");
    }
    Ok(())
}

async fn resolve_logs(
    client: &::kube::Client,
    target: &str,
    ns: Option<&str>,
) -> Result<(String, Vec<workloads::PodInfo>, Option<(String, String)>)> {
    if let Some((kind, name)) = workloads::parse_kind(target) {
        let ns = ns.context("-n <namespace> is needed with kind/name")?;
        if kind == "Pod" {
            let pods = workloads::pods(client, Some(ns), None)
                .await?
                .into_iter()
                .filter(|p| p.name == name)
                .collect();
            return Ok((ns.into(), pods, None));
        }
        let w = workloads::workload(client, kind, ns, name).await?;
        return Ok((
            ns.into(),
            workloads::workload_pods(client, &w).await?,
            Some((kind.into(), name.into())),
        ));
    }
    if let Some(ns) = ns {
        let pods: Vec<_> = workloads::pods(client, Some(ns), None)
            .await?
            .into_iter()
            .filter(|p| p.name == target)
            .collect();
        if !pods.is_empty() {
            return Ok((ns.into(), pods, None));
        }
    }
    let (ans, app) = argo::find(client, target)
        .await
        .with_context(|| format!("{target} is neither a pod (with -n), kind/name, nor an app"))?;
    let detail = argo::get(client, &ans, &app, None).await?;
    let first = detail["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| {
            ["Deployment", "StatefulSet", "DaemonSet"].contains(&r["kind"].as_str().unwrap_or(""))
        })
        .context("this app has no Deployment, StatefulSet or DaemonSet")?;
    let (kind, wns, name) = (
        first["kind"].as_str().unwrap(),
        first["namespace"].as_str().unwrap_or(&ans),
        first["name"].as_str().unwrap(),
    );
    let w = workloads::workload(client, kind, wns, name).await?;
    Ok((
        wns.into(),
        workloads::workload_pods(client, &w).await?,
        Some((kind.into(), name.into())),
    ))
}

async fn run_async(cmd: Cmd, cluster: Option<String>, json_out: bool) -> Result<()> {
    let cluster = cluster.as_deref();
    match cmd {
        Cmd::Add {
            name,
            context,
            stage,
            kubeconfig,
        } => {
            let (c, found) = serve::add(
                &name,
                context.as_deref(),
                stage.as_deref(),
                kubeconfig.as_deref(),
            )
            .await?;
            if json_out {
                return print_json(
                    &json!({ "cluster": serve::cluster_row(&name, &c), "notes": found.notes }),
                );
            }
            println!("added {name} (context {}, stage {})", c.context, c.stage);
            print_found(&name, &c, &found);
            Ok(())
        }
        Cmd::Rm { name } => {
            if !config::load()?.clusters.contains_key(&name) {
                bail!("no cluster named {name}");
            }
            let revoked = revoke_grafana(&name).await;
            let mut cfg = config::load()?;
            cfg.clusters.remove(&name);
            config::save(&cfg)?;
            grafana::forget_token(&name)?;
            println!("removed {name}{revoked}");
            Ok(())
        }
        Cmd::Discover {
            name,
            metrics_url,
            logs_url,
        } => {
            let (name, mut c, client) = client(name.as_deref().or(cluster)).await?;
            if let Some(url) = metrics_url {
                c.metrics = Some(discover::metrics_url(&client, &url).await?);
            }
            if let Some(url) = logs_url {
                c.logs = Some(discover::logs_url(&client, &url).await?);
            }
            let mut found = discover::discover(&client).await?;
            serve::apply(&mut c, &found);
            grafana::auto_connect(&name, &c, &client, &mut found.notes).await;
            let mut cfg = config::load()?;
            cfg.clusters.insert(name.clone(), c.clone());
            config::save(&cfg)?;
            if json_out {
                return print_json(
                    &json!({ "cluster": serve::cluster_row(&name, &c), "notes": found.notes }),
                );
            }
            println!("{name}:");
            print_found(&name, &c, &found);
            Ok(())
        }
        Cmd::Ls => {
            let cfg = config::load()?;
            if json_out {
                return print_json(
                    &cfg.clusters
                        .iter()
                        .map(|(n, c)| serve::cluster_row(n, c))
                        .collect::<Vec<_>>(),
                );
            }
            let mut rows = vec![vec![
                "NAME".into(),
                "STAGE".into(),
                "CONTEXT".into(),
                "ARGO CD".into(),
                "METRICS".into(),
                "LOGS".into(),
                "GRAFANA".into(),
            ]];
            for (n, c) in &cfg.clusters {
                rows.push(vec![
                    n.clone(),
                    c.stage.clone(),
                    c.context.clone(),
                    if c.argocd.is_some() {
                        "✓".into()
                    } else {
                        "-".into()
                    },
                    c.metrics.as_ref().map_or("-".into(), |m| m.kind.clone()),
                    c.logs
                        .as_ref()
                        .map_or("pods only".into(), |m| m.kind.clone()),
                    match (&c.grafana, grafana::token(n)) {
                        (Some(_), Some(_)) => "connected".into(),
                        (Some(_), None) => "found".into(),
                        _ => "-".into(),
                    },
                ]);
            }
            table(&rows);
            Ok(())
        }
        Cmd::Status { namespace } => {
            let (name, c, client) = client(cluster).await?;
            let focus: Option<Vec<String>> =
                namespace.map(|n| n.split(',').map(String::from).collect());
            let mut out = workloads::overview(&client, focus.as_deref()).await?;
            let here = repo::at(&std::env::current_dir()?);
            if c.argocd.is_some() {
                out["apps"] = json!(argo::list(&client, Some(&here)).await.unwrap_or_default());
            }
            if json_out {
                return print_json(&out);
            }
            let nodes = out["nodes"].as_array().cloned().unwrap_or_default();
            let ready = nodes.iter().filter(|n| n["ready"] == true).count();
            println!(
                "{name} ({}) · {ready}/{} nodes ready · {} workloads · {} pods",
                c.stage,
                nodes.len(),
                out["workloads"],
                out["pods"]
            );
            for n in nodes
                .iter()
                .filter(|n| n["problems"].as_array().is_some_and(|p| !p.is_empty()))
            {
                println!(
                    "  ✗ node {}: {}",
                    n["name"].as_str().unwrap_or(""),
                    n["problems"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|p| p.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            let apps = out["apps"].as_array().cloned().unwrap_or_default();
            let bad_apps: Vec<_> = apps
                .iter()
                .filter(|a| a["sync"] != "Synced" || a["health"] != "Healthy")
                .collect();
            if !apps.is_empty() {
                println!(
                    "\nArgo CD: {} apps, {} not synced and healthy",
                    apps.len(),
                    bad_apps.len()
                );
                for a in bad_apps {
                    println!(
                        "  {} {}  {} · {}{}",
                        health_mark(a["health"].as_str().unwrap_or("")),
                        a["name"].as_str().unwrap_or(""),
                        a["sync"].as_str().unwrap_or(""),
                        a["health"].as_str().unwrap_or(""),
                        if a["ours"].is_null() {
                            ""
                        } else {
                            "  (this repo)"
                        }
                    );
                }
            }
            let ws = out["problem_workloads"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !ws.is_empty() {
                println!("\nWorkloads:");
                for w in ws {
                    println!(
                        "  ✗ {}/{} -n {}: {}",
                        w["kind"].as_str().unwrap_or(""),
                        w["name"].as_str().unwrap_or(""),
                        w["namespace"].as_str().unwrap_or(""),
                        w["problems"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter_map(|p| p.as_str())
                            .collect::<Vec<_>>()
                            .join("; ")
                    );
                }
            }
            let ps = out["problem_pods"].as_array().cloned().unwrap_or_default();
            if !ps.is_empty() {
                println!("\nPods:");
                for p in ps.iter().take(30) {
                    println!(
                        "  ✗ {} -n {}: {}",
                        p["name"].as_str().unwrap_or(""),
                        p["namespace"].as_str().unwrap_or(""),
                        p["problem"].as_str().unwrap_or("")
                    );
                }
            }
            let ev = out["warnings"].as_array().cloned().unwrap_or_default();
            if !ev.is_empty() {
                println!("\nWarnings (last hour):");
                for e in ev.iter().take(10) {
                    println!(
                        "  ! {} ago  {} -n {}  {}: {}",
                        e["age"].as_str().unwrap_or(""),
                        e["object"].as_str().unwrap_or(""),
                        e["namespace"].as_str().unwrap_or(""),
                        e["reason"].as_str().unwrap_or(""),
                        e["message"]
                            .as_str()
                            .unwrap_or("")
                            .lines()
                            .next()
                            .unwrap_or("")
                    );
                }
            }
            Ok(())
        }
        Cmd::Apps { mine } => {
            let (_, _, client) = client(cluster).await?;
            let here = repo::at(&std::env::current_dir()?);
            let apps: Vec<_> = argo::list(&client, Some(&here))
                .await?
                .into_iter()
                .filter(|a| !mine || a.ours.is_some())
                .collect();
            if json_out {
                return print_json(&apps);
            }
            let mut rows = vec![vec![
                "".into(),
                "APP".into(),
                "SYNC".into(),
                "HEALTH".into(),
                "REVISION".into(),
                "SOURCE".into(),
                "".into(),
            ]];
            for a in apps {
                rows.push(vec![
                    health_mark(&a.health).into(),
                    a.name,
                    a.sync,
                    a.health,
                    a.revision
                        .map(|r| r.chars().take(8).collect())
                        .unwrap_or_default(),
                    format!(
                        "{}{}",
                        a.sources.first().cloned().unwrap_or_default(),
                        a.path.map(|p| format!(" {p}")).unwrap_or_default()
                    ),
                    a.ours
                        .map(|o| format!("this repo ({o})"))
                        .unwrap_or_default(),
                ]);
            }
            table(&rows);
            Ok(())
        }
        Cmd::App { name } => {
            let (_, _, client) = client(cluster).await?;
            let (ns, n) = argo::find(&client, &name).await?;
            let here = repo::at(&std::env::current_dir()?);
            let d = argo::get(&client, &ns, &n, Some(&here)).await?;
            if json_out {
                return print_json(&d);
            }
            let a = &d["app"];
            println!(
                "{} · {} · {}",
                n,
                a["sync"].as_str().unwrap_or(""),
                a["health"].as_str().unwrap_or("")
            );
            println!(
                "  source: {} {} @ {}",
                a["sources"][0].as_str().unwrap_or(""),
                a["path"].as_str().unwrap_or(""),
                a["target_revision"].as_str().unwrap_or("")
            );
            println!(
                "  synced to {} · auto-sync {}",
                a["revision"].as_str().unwrap_or("?"),
                if a["auto_sync"] == true { "on" } else { "off" }
            );
            if let Some(op) = a["operation"].as_object() {
                println!(
                    "  last operation: {} {}",
                    op["phase"].as_str().unwrap_or(""),
                    op["message"].as_str().unwrap_or("")
                );
            }
            println!();
            let mut rows = vec![vec![
                "".into(),
                "KIND".into(),
                "NAME".into(),
                "NAMESPACE".into(),
                "SYNC".into(),
                "HEALTH".into(),
            ]];
            for r in d["resources"].as_array().into_iter().flatten() {
                rows.push(vec![
                    health_mark(r["health"].as_str().unwrap_or("Healthy")).into(),
                    r["kind"].as_str().unwrap_or("").into(),
                    r["name"].as_str().unwrap_or("").into(),
                    r["namespace"].as_str().unwrap_or("").into(),
                    r["status"].as_str().unwrap_or("").into(),
                    format!(
                        "{}{}",
                        r["health"].as_str().unwrap_or(""),
                        r["message"]
                            .as_str()
                            .map(|m| format!(": {m}"))
                            .unwrap_or_default()
                    ),
                ]);
            }
            table(&rows);
            Ok(())
        }
        Cmd::Workloads { namespace } => {
            let (_, _, client) = client(cluster).await?;
            let ws = workloads::workloads(&client, namespace.as_deref()).await?;
            if json_out {
                return print_json(&ws);
            }
            let mut rows = vec![vec![
                "".into(),
                "NAMESPACE".into(),
                "KIND".into(),
                "NAME".into(),
                "READY".into(),
                "AGE".into(),
                "PROBLEMS".into(),
            ]];
            for w in ws {
                rows.push(vec![
                    if w.problems.is_empty() {
                        "✓".into()
                    } else {
                        "✗".into()
                    },
                    w.namespace,
                    w.kind.into(),
                    w.name,
                    if w.kind == "CronJob" {
                        format!("{} active", w.ready)
                    } else {
                        format!("{}/{}", w.ready, w.desired)
                    },
                    w.age,
                    w.problems.join("; "),
                ]);
            }
            table(&rows);
            Ok(())
        }
        Cmd::Pods {
            namespace,
            selector,
        } => {
            let (_, _, client) = client(cluster).await?;
            let ps = workloads::pods(&client, namespace.as_deref(), selector.as_deref()).await?;
            if json_out {
                return print_json(&ps);
            }
            let mut rows = vec![vec![
                "NAMESPACE".into(),
                "POD".into(),
                "READY".into(),
                "STATUS".into(),
                "RESTARTS".into(),
                "AGE".into(),
                "NODE".into(),
                "PROBLEM".into(),
            ]];
            for p in ps {
                rows.push(vec![
                    p.namespace,
                    p.name,
                    p.ready,
                    p.status,
                    match p.last_restart {
                        Some(a) => format!("{} ({a} ago)", p.restarts),
                        None => p.restarts.to_string(),
                    },
                    p.age,
                    p.node.unwrap_or_default(),
                    p.problem.unwrap_or_default(),
                ]);
            }
            table(&rows);
            Ok(())
        }
        Cmd::Logs {
            target,
            namespace,
            since,
            tail,
            grep,
            previous,
            container,
            history,
        } => {
            let (_, c, client) = client(cluster).await?;
            let since_s = since.as_deref().map(kube::parse_duration).transpose()?;
            let (ns, pods, workload) = resolve_logs(&client, &target, namespace.as_deref()).await?;
            if history {
                let ep = c.logs.as_ref().context("no log backend in this cluster (vigie discover looks again); without --history, logs come from the pods")?;
                let (kind, name) = workload.context("--history works on a workload or an app")?;
                let sel = obs::Selector {
                    namespace: ns,
                    pod_re: obs::pod_regex(&kind, &name),
                };
                let q = obs::workload_log_query(ep, &sel, grep.as_deref());
                let mut lines = obs::logs(
                    &client,
                    ep,
                    &q,
                    since_s.unwrap_or(3600),
                    tail as usize,
                    None,
                )
                .await?;
                lines.reverse();
                if json_out {
                    return print_json(&lines);
                }
                for l in lines {
                    let pod = l
                        .labels
                        .get("pod")
                        .or(l.labels.get("kubernetes.pod_name"))
                        .and_then(|p| p.as_str())
                        .unwrap_or("");
                    println!("{pod}  {}", l.line);
                }
                return Ok(());
            }
            if pods.is_empty() {
                bail!("no pod found for {target}");
            }
            let o = workloads::LogOpts {
                since: since_s,
                tail,
                previous,
                container,
                grep,
            };
            let lines = workloads::logs(&client, &ns, &pods, &o).await?;
            if json_out {
                return print_json(&lines);
            }
            let several = pods.len() > 1 || pods.iter().any(|p| p.containers.len() > 1);
            for l in lines {
                if several {
                    println!("{}/{}  {}", l.pod, l.container, l.line);
                } else {
                    println!("{}", l.line);
                }
            }
            Ok(())
        }
        Cmd::Events {
            namespace,
            name,
            warnings,
            since,
        } => {
            let (_, _, client) = client(cluster).await?;
            let ev: Vec<_> = workloads::events(
                &client,
                namespace.as_deref(),
                name.as_deref(),
                kube::parse_duration(&since)?,
            )
            .await?
            .into_iter()
            .filter(|e| !warnings || e.warning)
            .collect();
            if json_out {
                return print_json(&ev);
            }
            let mut rows = vec![vec![
                "AGE".into(),
                "".into(),
                "NAMESPACE".into(),
                "OBJECT".into(),
                "REASON".into(),
                "MESSAGE".into(),
            ]];
            for e in ev {
                rows.push(vec![
                    e.age,
                    if e.warning { "!".into() } else { "".into() },
                    e.namespace,
                    e.object,
                    format!(
                        "{}{}",
                        e.reason,
                        if e.count > 1 {
                            format!(" ×{}", e.count)
                        } else {
                            String::new()
                        }
                    ),
                    e.message.lines().next().unwrap_or("").into(),
                ]);
            }
            table(&rows);
            Ok(())
        }
        Cmd::Promql { query, since } => {
            let (_, c, client) = client(cluster).await?;
            let ep = c
                .metrics
                .as_ref()
                .context("no metrics backend in this cluster (`vigie discover` looks again)")?;
            let series =
                obs::range(&client, ep, &query, kube::parse_duration(&since)?, None).await?;
            if json_out {
                return print_json(&series);
            }
            if series.is_empty() {
                println!("no data");
            }
            for s in series {
                let labels: Vec<String> = s
                    .labels
                    .iter()
                    .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                    .collect();
                let last = s.points.last().map(|p| p.1);
                let (min, max) = s
                    .points
                    .iter()
                    .fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
                println!(
                    "{{{}}}  last {}  min {}  max {}  ({} points)",
                    labels.join(", "),
                    last.map_or("-".into(), fmt_num),
                    fmt_num(min),
                    fmt_num(max),
                    s.points.len()
                );
            }
            Ok(())
        }
        Cmd::Logql {
            query,
            since,
            limit,
        } => {
            let (_, c, client) = client(cluster).await?;
            let ep = c
                .logs
                .as_ref()
                .context("no log backend in this cluster (`vigie discover` looks again)")?;
            let mut lines = obs::logs(
                &client,
                ep,
                &query,
                kube::parse_duration(&since)?,
                limit,
                None,
            )
            .await?;
            lines.reverse();
            if json_out {
                return print_json(&lines);
            }
            for l in lines {
                println!("{}", l.line);
            }
            Ok(())
        }
        Cmd::Why { target, namespace } => {
            let (_, _, client) = client(cluster).await?;
            let report = match workloads::parse_kind(&target) {
                Some((kind, name)) => {
                    why::workload(
                        &client,
                        kind,
                        namespace
                            .as_deref()
                            .context("-n <namespace> is needed with kind/name")?,
                        name,
                    )
                    .await?
                }
                None => {
                    let (ns, n) = argo::find(&client, &target).await?;
                    why::app(&client, &ns, &n).await?
                }
            };
            if json_out {
                return print_json(&report);
            }
            print!("{}", report.text());
            Ok(())
        }
        Cmd::Watch {
            rev,
            settle,
            timeout,
            once,
        } => watch(cluster, json_out, &rev, &settle, &timeout, once).await,
        Cmd::Alerts => {
            let cfg = config::load()?;
            let here = repo::at(&std::env::current_dir()?);
            let mut all = vec![];
            for (name, c) in cfg
                .clusters
                .iter()
                .filter(|(n, c)| c.alerts != Some(false) && cluster.is_none_or(|w| w == n.as_str()))
            {
                let client = kube::client(c).await?;
                all.extend(alerts::check(name, c, &client, &cfg.alerts, Some(&here)).await?);
            }
            if json_out {
                return print_json(&all);
            }
            if !cfg.alerts.enabled {
                println!(
                    "alerts are off (`enabled = false` under [alerts] in {})",
                    config::path().display()
                );
            }
            if all.is_empty() {
                println!(
                    "nothing alerts (stages {}; this repo's apps on any stage)",
                    cfg.alerts.stages.join(", ")
                );
            }
            for a in all {
                println!(
                    "{} {}{}",
                    if a.level == "error" { "✗" } else { "!" },
                    a.title,
                    if a.sound { "  (sound)" } else { "" }
                );
                if !a.body.is_empty() {
                    println!("    {}", a.body);
                }
            }
            Ok(())
        }
        Cmd::Dashboards { workloads } => {
            let (name, c, client) = client(cluster).await?;
            let all = dashboards::list_for(&client, &name, &c).await?;
            let shown: Vec<&dashboards::Dashboard> = if workloads {
                dashboards::for_workload(&all)
            } else {
                all.iter().collect()
            };
            if json_out {
                return print_json(
                    &shown
                        .iter()
                        .map(|d| dashboards::summary(d))
                        .collect::<Vec<_>>(),
                );
            }
            if shown.is_empty() {
                println!(
                    "{}",
                    if c.grafana.is_some() && grafana::token(&name).is_some() {
                        "Grafana has no dashboard"
                    } else {
                        "no Grafana dashboard found (ConfigMaps labelled grafana_dashboard, or GrafanaDashboard resources; `vigie grafana-connect` reads all of Grafana's)"
                    }
                );
            }
            let mut rows = vec![vec![
                "TITLE".into(),
                "ABOUT".into(),
                "PANELS".into(),
                "VARIABLES".into(),
            ]];
            for d in shown {
                rows.push(vec![
                    d.title.clone(),
                    d.scope.into(),
                    d.panels.len().to_string(),
                    d.vars
                        .iter()
                        .map(|v| v.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                ]);
            }
            table(&rows);
            Ok(())
        }
        Cmd::Dashboard {
            name,
            target,
            namespace,
            since,
        } => {
            let (cname, c, client) = client(cluster).await?;
            let d = dashboards::load(&client, &cname, &c, &name).await?;
            let workload = match target.as_deref() {
                Some(t) => Some(
                    workloads::parse_kind(t)
                        .context("--for takes kind/name: deploy/api, sts/db")?,
                ),
                None => None,
            };
            let vars = dashboards::context(namespace.as_deref(), workload);
            let out = dashboards::render_for(
                &client,
                &cname,
                &c,
                &d,
                &vars,
                kube::parse_duration(&since)?,
                None,
            )
            .await?;
            if json_out {
                return print_json(&out);
            }
            println!("{}", d.title);
            for p in out["panels"].as_array().into_iter().flatten() {
                let unit = p["unit"].as_str().unwrap_or("");
                println!(
                    "\n  {}{}",
                    p["title"].as_str().unwrap_or(""),
                    if unit.is_empty() {
                        String::new()
                    } else {
                        format!(" ({unit})")
                    }
                );
                if let Some(e) = p["error"].as_str() {
                    println!("    ✗ {e}");
                }
                if let Some(text) = p["content"].as_str() {
                    for l in text.lines() {
                        println!("    {l}");
                    }
                    continue;
                }
                let series = p["series"].as_array().cloned().unwrap_or_default();
                if let Some(t) = p["table"].as_object()
                    && series.is_empty()
                {
                    let mut rows = vec![
                        t["columns"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|c| c.as_str().unwrap_or("").to_string())
                            .collect::<Vec<_>>(),
                    ];
                    for r in t["rows"].as_array().into_iter().flatten() {
                        rows.push(
                            r.as_array()
                                .into_iter()
                                .flatten()
                                .map(|v| {
                                    v.as_str()
                                        .map(String::from)
                                        .unwrap_or_else(|| v.to_string())
                                })
                                .collect(),
                        );
                    }
                    table(&rows);
                    continue;
                }
                if series.is_empty() && p["error"].is_null() {
                    println!("    no data");
                }
                for s in series {
                    let last = s["points"]
                        .as_array()
                        .and_then(|a| a.last())
                        .and_then(|p| p[1].as_f64());
                    println!(
                        "    {}  {}",
                        last.map_or("-".into(), fmt_num),
                        s["name"].as_str().unwrap_or("")
                    );
                }
                if p["more"].as_u64().unwrap_or(0) > 0 {
                    println!("    … and {} more", p["more"]);
                }
            }
            Ok(())
        }
        Cmd::Refresh { app, hard } => {
            let (_, _, client) = client(cluster).await?;
            let (ns, n) = argo::find(&client, &app).await?;
            argo::refresh(&client, &ns, &n, hard).await?;
            println!("asked Argo CD to refresh {n}");
            Ok(())
        }
        Cmd::Sync {
            app,
            prune,
            confirm,
        } => {
            let (name, c, client) = client(cluster).await?;
            guard(&name, &c, confirm.as_deref())?;
            let (ns, n) = argo::find(&client, &app).await?;
            argo::sync(&client, &ns, &n, prune).await?;
            println!("sync of {n} started (`vigie app {n}` follows it)");
            Ok(())
        }
        Cmd::GrafanaConnect {
            name,
            url,
            token_stdin,
            confirm,
        } => {
            let (name, mut c, client) = client(name.as_deref().or(cluster)).await?;
            let ep = match url {
                Some(u) => config::Endpoint {
                    kind: "grafana".into(),
                    url: Some(u),
                    ..Default::default()
                },
                None => match c.grafana.clone() {
                    Some(g) => g,
                    None => {
                        let services =
                            ::kube::Api::<k8s_openapi::api::core::v1::Service>::all(client.clone())
                                .list(&Default::default())
                                .await
                                .map_err(kube::explain)?
                                .items;
                        grafana::find(&client, &services)
                            .await
                            .context("no Grafana found in this cluster: --url <its URL>")?
                    }
                },
            };
            let token = if token_stdin {
                let mut t = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)?;
                t.trim().to_string()
            } else {
                guard(&name, &c, confirm.as_deref()).map_err(|_| {
                    anyhow::anyhow!("{name} is prod: this makes a service account in its Grafana; add --confirm {name} (only if the user asked for this)")
                })?;
                let login = grafana::admin_login(&client, &ep).await;
                let made = match &login {
                    Ok((user, pass)) => grafana::make_token(&client, &ep, &name, user, pass).await,
                    Err(e) => Err(anyhow::anyhow!("{e:#}")),
                };
                match made {
                    Ok(t) => t,
                    Err(e) => {
                        // Can't read the Secret, or its password is stale: ask.
                        eprintln!(
                            "vigie couldn't use Grafana's admin login from the cluster: {e:#}"
                        );
                        let user = login.map(|(u, _)| u).unwrap_or_else(|_| "admin".into());
                        let pass = read_hidden(&format!(
                            "Grafana password for {user} (used once, not kept): "
                        ))
                        .context(
                            "or pass a token you made: vigie grafana-connect --token-stdin < token",
                        )?;
                        grafana::make_token(&client, &ep, &name, &user, &pass).await?
                    }
                }
            };
            anyhow::ensure!(!token.is_empty(), "no token");
            let n = grafana::check(&client, &ep, &token)
                .await
                .context("the token doesn't work")?;
            let path = grafana::save_token(&name, &token)?;
            c.grafana = Some(ep.clone());
            let mut cfg = config::load()?;
            cfg.clusters.insert(name.clone(), c);
            config::save(&cfg)?;
            if json_out {
                return print_json(
                    &json!({ "cluster": name, "grafana": ep.describe(), "dashboards": n, "token": path }),
                );
            }
            println!(
                "{name}: Grafana connected ({}), {n} dashboards; its token is in {}",
                ep.describe(),
                path.display()
            );
            Ok(())
        }
        Cmd::GrafanaForget { name } => {
            let (name, _, _) = client(name.as_deref().or(cluster)).await?;
            let revoked = revoke_grafana(&name).await;
            if grafana::forget_token(&name)? {
                println!("{name}: Grafana token forgotten{revoked}");
            } else {
                println!("{name}: no Grafana token");
            }
            Ok(())
        }
        Cmd::Restart {
            target,
            namespace,
            confirm,
        } => {
            let (name, c, client) = client(cluster).await?;
            guard(&name, &c, confirm.as_deref())?;
            let (kind, w) = workloads::parse_kind(&target)
                .context("restart takes kind/name: deploy/api, sts/db, ds/agent")?;
            workloads::restart(&client, kind, &namespace, w).await?;
            println!("restarting {kind}/{w}");
            Ok(())
        }
        Cmd::Contexts | Cmd::Serve { .. } | Cmd::Setup { .. } | Cmd::Path | Cmd::Update => {
            unreachable!()
        }
    }
}

async fn watch(
    cluster: Option<&str>,
    json_out: bool,
    rev: &str,
    settle: &str,
    timeout: &str,
    once: bool,
) -> Result<()> {
    use deploy::State;
    let (settle, timeout) = (
        kube::parse_duration(settle)?,
        kube::parse_duration(timeout)?,
    );
    let dir = std::env::current_dir()?;
    let here = repo::at(&dir);
    let c = deploy::commit(&dir, rev, &here)?;
    let cfg = config::load()?;
    let mut clusters = vec![];
    let mut skipped = vec![];
    for (name, k) in &cfg.clusters {
        if cluster.is_some_and(|w| w != name) || (cluster.is_none() && k.prod()) {
            if k.prod() && cluster.is_none() {
                skipped.push(name.clone());
            }
            continue;
        }
        clusters.push((name.clone(), k.clone(), kube::client(k).await?));
    }
    if clusters.is_empty() {
        bail!("no cluster to follow it on (prod ones only with -c)");
    }
    if !json_out {
        println!("{} {}", c.short, c.subject);
        if !skipped.is_empty() {
            println!(
                "  (not on {}: prod, -c to follow it there)",
                skipped.join(", ")
            );
        }
    }
    let started = std::time::Instant::now();
    let mut seen: std::collections::HashMap<String, (State, String)> = Default::default();
    loop {
        let c = deploy::commit(&dir, &c.sha, &here)?;
        let (all, errors) = deploy::everywhere(&clusters, &c, &here, settle).await?;
        if all.is_empty() {
            let why: Vec<String> = errors.iter().map(|(n, e)| format!("{n}: {e}")).collect();
            bail!(
                "no Argo CD app deploys {} on {}{}",
                here.name,
                clusters
                    .iter()
                    .map(|c| c.0.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                if why.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", why.join("; "))
                }
            );
        }
        let finished = all.iter().all(|f| f.state.finished());
        let timed_out = started.elapsed().as_secs() as i64 >= timeout;
        let width = all
            .iter()
            .map(|f| f.cluster.len() + f.app.len() + 1)
            .max()
            .unwrap_or(0);
        if !json_out {
            for f in &all {
                for s in f.steps.iter().filter(|s| s.state != State::Skipped) {
                    let key = format!("{}/{}/{}", f.cluster, f.app, s.name);
                    let now = (s.state, s.detail.clone());
                    let changed = seen
                        .get(&key)
                        .is_none_or(|(st, d)| *st != s.state || (once && *d != s.detail));
                    if changed && (s.state != State::Waiting || once || !s.detail.is_empty()) {
                        println!(
                            "  {} {:<width$} {:<10} {}",
                            s.state.mark(),
                            format!("{}/{}", f.cluster, f.app),
                            s.name,
                            s.detail
                        );
                    }
                    seen.insert(key, now);
                }
            }
        }
        if once || finished || timed_out {
            if json_out {
                return print_json(
                    &json!({ "commit": c, "follows": all, "not_followed": skipped }),
                );
            }
            for f in &all {
                let verdict = match f.state {
                    State::Done => format!("live on {}/{}", f.cluster, f.app),
                    State::Failed => format!("failed on {}/{}", f.cluster, f.app),
                    State::Unknown => format!("can't tell on {}/{}", f.cluster, f.app),
                    _ => format!("not there yet on {}/{}", f.cluster, f.app),
                };
                println!("{} {} {verdict}", f.state.mark(), c.short);
                for e in &f.evidence {
                    println!("    {e}");
                }
            }
            if once {
                return Ok(());
            }
            if all.iter().any(|f| f.state == State::Failed) {
                std::process::exit(1);
            }
            if !finished {
                std::process::exit(2);
            }
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

fn fmt_num(v: f64) -> String {
    let a = v.abs();
    if a >= 1e9 {
        format!("{:.2}G", v / 1e9)
    } else if a >= 1e6 {
        format!("{:.2}M", v / 1e6)
    } else if a >= 1e3 {
        format!("{:.2}k", v / 1e3)
    } else if a >= 1.0 || a == 0.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.4}")
    }
}

fn print_found(name: &str, c: &config::Cluster, f: &discover::Found) {
    match &c.argocd {
        Some(a) => println!("  Argo CD   ✓ apps in {}", a.namespaces.join(", ")),
        None => println!("  Argo CD   -"),
    }
    match &c.metrics {
        Some(m) => println!("  metrics   ✓ {}", m.describe()),
        None => println!("  metrics   -"),
    }
    match &c.logs {
        Some(m) => println!("  logs      ✓ {}", m.describe()),
        None => println!("  logs      from the pods (no Loki or VictoriaLogs found)"),
    }
    match &c.grafana {
        Some(g) if grafana::token(name).is_some() => println!(
            "  Grafana   ✓ {} (connected: all its dashboards)",
            g.describe()
        ),
        Some(g) => println!(
            "  Grafana   {} (`vigie grafana-connect {name}` reads all its dashboards)",
            g.describe()
        ),
        None => println!("  Grafana   -"),
    }
    let misses: Vec<_> = f
        .notes
        .iter()
        .filter(|n| !n.contains("doesn't answer") || c.metrics.is_none() || c.logs.is_none())
        .collect();
    for n in misses {
        println!("  · {n}");
    }
}
