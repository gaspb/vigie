# vigie

![vigie in herdr: a crash-looping deployment on staging, what's wrong with it (the container's last lines before it crashed), its memory and restarts, and its pods](docs/hero.png)

Your Kubernetes clusters, their Argo CD apps, metrics and logs: in [herdr](https://herdr.dev) for you, in the terminal
for your coding agents. Nothing to configure: add a cluster from your kubeconfig, vigie finds what it runs.

- **Nothing to set up.** `vigie add stg` takes the kubeconfig context, then finds Argo CD, a Prometheus-compatible
  backend (Prometheus, VictoriaMetrics, Thanos, Mimir) and Loki or VictoriaLogs by itself. No port-forward to run, no
  token: they're reached through the API server with your kubeconfig's credentials (or a port-forward vigie opens
  itself, when a NetworkPolicy keeps the API server out).
- **What's wrong first.** Failing pods and workloads, apps not synced or healthy, recent warnings, before anything else.
  `vigie why <app>` puts Argo CD's status, the failing pods, their last log lines before the crash and the warnings
  in one answer.
- **Your Grafana dashboards, without Grafana.** The dashboards provisioned in the cluster (kube-prometheus-stack's,
  your own ConfigMaps, grafana-operator's) run against its Prometheus, their variables filled for the workload you're
  looking at.
- **Your repo's apps.** The Argo CD apps that deploy the repo you're in (by git remote, image or name) come first.
- **Built for agents.** Every command takes `--json`; `vigie --skill` tells an agent how to use it. Changes (sync,
  restart) on a prod cluster need its name, and the guide tells agents never to add it on their own.
- **Light.** One binary, a small engine for the panel that stops when it's idle.

## Quick start

```sh
curl -LsSf https://github.com/gaspb/vigie/releases/latest/download/vigie-installer.sh | sh
vigie contexts            # your kubeconfig's contexts
vigie add stg --context gke_acme_europe-west1_staging
vigie                     # what needs a look
vigie setup herdr         # the Clusters panel in herdr (optional)
```

macOS and Linux (Intel and ARM). `vigie update` updates it later. With Rust: `cargo install --locked vigie`.

Or ask your agent: "add my staging cluster to vigie". For Claude Code, add to `~/.claude/CLAUDE.md`:

```
- My Kubernetes clusters are in vigie. Before using kubectl or asking which cluster, run `vigie --skill` and follow it.
```

## Commands

```
vigie                        what needs a look in the cluster (same as `vigie status`)
vigie contexts               your kubeconfig's contexts (✓ = added)
vigie add <name> [--context c] [--stage stg]   add a cluster and discover what it has
vigie discover [<name>]      look again (Argo CD, metrics, logs)
vigie discover <name> --metrics-url <url> [--logs-url <url>]   use these instead (an ingress, a VPN address)
vigie ls                     the clusters, and what each has
vigie apps [--mine]          Argo CD apps, this repo's first
vigie app <app>              resources, sync and health of each, last operation
vigie why <app>              what's wrong, all in one: also `vigie why deploy/api -n ns`
vigie workloads [-n ns]      Deployments, StatefulSets, DaemonSets, CronJobs
vigie pods [-n ns] [-l sel]  pods, problems first
vigie logs <app | deploy/api -n ns | pod -n ns> [--since 15m] [--grep x] [--previous] [--history]
vigie events [-n ns] [--name x] [-w]
vigie dashboards [--workloads]          the cluster's Grafana dashboards
vigie dashboard <title> [--for deploy/api -n ns] [--since 1h]   a dashboard's panels, last value per series
vigie promql '<query>' [--since 1h]
vigie logql '<query>' [--since 1h]
vigie refresh <app> [--hard]           ask Argo CD to compare with git again
vigie sync <app> [--confirm <cluster>] sync an app (the name is needed on prod)
vigie restart deploy/api -n ns [--confirm <cluster>]
vigie serve --ensure | --stop          the engine behind the panel
vigie setup herdr
vigie update                           update vigie (the panel and the engine follow)
```

`-c <cluster>` (or `VIGIE_CLUSTER`) picks the cluster when there are several; otherwise the only one, or `default`
in the file. `--json` works everywhere.

## The file

`~/.config/vigie/vigie.toml` (`vigie path`; `$VIGIE_HOME` moves it). Discovery writes it; edit it when it guessed wrong:

```toml
default = "stg"

[cluster.stg]
context = "gke_acme_europe-west1_staging"
stage = "stg"

[cluster.stg.argocd]
namespaces = ["argocd"]

[cluster.stg.metrics]
kind = "prometheus"                              # victoriametrics, thanos, mimir
service = "monitoring/prometheus-operated:9090"  # namespace/name:port, through the API server
# url = "https://prometheus.internal"           # or straight to a URL (kept over what discovery finds)
# path = "/select/0/prometheus"                 # a prefix before /api/v1 (vmselect, Mimir)

[cluster.stg.logs]
kind = "loki"                                    # victorialogs
service = "logging/loki-gateway:80"
```

- `stage`: guessed from the context's name (`kind-…`, `minikube`, `docker-desktop` are `local`; `prod`, `stg`, `dev`
  in the name). Sync, restart and deleting a pod happen at once on local/dev/test, after a click elsewhere, and on
  `prod` after typing the cluster's name (`--confirm <name>` in the CLI).
- Reaching Prometheus or Loki through the API server needs `get` on `services/proxy` in their namespace. When the API
  server can't reach them (a NetworkPolicy that only lets pods in), vigie port-forwards to one of their pods instead,
  which needs `create` on `pods/portforward`. Or set `url` (`vigie discover <name> --metrics-url …`).
- Loki labelled the OpenTelemetry way (`k8s_namespace_name`, `k8s_pod_name`) is detected; see `labels` in the file.
- Logs come from the pods themselves (live) unless you ask for history (`--history`, or **History** in the panel),
  which uses the log backend: older lines, and pods that are gone.

## herdr

`vigie setup herdr` installs the **Clusters** panel (carried by the binary, so it always matches the engine) and gives
vigie panes their name and icon. Open it from the command palette (Ctrl+Shift+P: **Clusters**), or from a key in
`~/.config/herdr-app/keys.json`:

```json
{ "global": { "ctrl-alt-k": { "command": "tab.new", "args": { "mod": "vigie", "name": "Clusters" } } } }
```

![](docs/overview.png)

- **Tree**: your clusters (stage colour, how many things need a look), then this repo's apps, the other Argo CD apps,
  and namespaces → workloads. The filter narrows apps, namespaces and workloads.
- **Needs a look**: apps not synced or healthy, failing workloads and pods, the last hour's warnings, nodes.
- **App**: sync and health, the last sync, what's wrong (opened by itself when it isn't healthy), CPU and memory of
  its workloads, its resources (a workload opens it, anything else shows the object), its history. **Refresh**,
  **Sync**, **Ask agent**.

  ![](docs/app.png)

- **Workload**: CPU, memory and restarts, its pods (click for their logs, right-click to delete one), **the metrics it
  exposes itself** (click one to chart it: a rate for counters, p95 for histograms), events. **Logs**, **Restart**.
- **Logs**: merged from all the workload's pods, following; **History** asks Loki or VictoriaLogs instead. A filter, a
  time range, click a line to copy it.

  ![](docs/logs.png)

- **Grafana dashboards**: a workload lists the dashboards about a workload or a pod (kube-prometheus-stack's Compute
  Resources and Networking ones, or yours); one opens with its variables filled for it. **Dashboards** on a cluster
  lists them all. They're read from ConfigMaps labelled `grafana_dashboard` and grafana-operator's GrafanaDashboards,
  so no Grafana URL or token; Prometheus panels are shown, Loki ones aren't yet.

  ![](docs/dashboard.png)

- **Metrics / Logs queries**: PromQL or LogQL, charted.
- **Ask agent**: your question, with what vigie found (and the crashed containers' last lines, on local/dev/test
  clusters only), starts an agent in its own tab, or goes to one running in the space.
- **No cluster yet**: the panel lists your kubeconfig's contexts; one click adds one.

## Engine: `vigie serve`

A local server for the panel, with the same config as the CLI. `vigie serve --ensure` starts it in the background if
it isn't running (one per user) and prints `{url, token, …}`; it stops after an hour without requests. It listens on
`127.0.0.1` on a random port; every request needs `Authorization: Bearer <token>` and a `Host` of `127.0.0.1:<port>`.
The token is in `~/.local/state/vigie/serve.json`, readable only by you.

| | |
| --- | --- |
| `GET /clusters?cwd=` · `POST /clusters` `{name, context?, stage?}` · `DELETE /clusters/:c` · `POST /clusters/:c/discover` | |
| `GET /contexts` | the kubeconfig's contexts, and which are added |
| `GET /clusters/:c/overview?cwd=` | nodes, problem pods and workloads, warnings, apps (this repo's marked) |
| `GET /clusters/:c/apps?cwd=` · `GET /clusters/:c/apps/:ns/:app` · `POST …/refresh` `{hard}` · `POST …/sync` `{confirm, prune}` | Argo CD |
| `GET /clusters/:c/namespaces` · `/workloads?ns=` · `/workloads/:kind/:ns/:name` · `/pods?ns=&selector=` · `/events?ns=&name=&range=` | |
| `GET /clusters/:c/workloads/:kind/:ns/:name/logs?since=&tail=&grep=&pod=&source=backend` · `GET /clusters/:c/pods/:ns/:pod/logs` | |
| `GET /clusters/:c/workloads/:kind/:ns/:name/metrics?range=` | CPU, memory, restarts, and the metrics its pods expose |
| `POST /clusters/:c/workloads/:kind/:ns/:name/restart` `{confirm}` · `DELETE /clusters/:c/pods/:ns/:pod?confirm=` | |
| `POST /clusters/:c/promql` · `/logql` `{query, range, step?, limit?}` | |
| `GET /clusters/:c/why?app=` or `?kind=&ns=&name=` | the report `vigie why` prints |
| `GET /clusters/:c/dashboards` · `POST /clusters/:c/dashboards/render` `{id, namespace?, kind?, name?, range?}` | Grafana dashboards found in the cluster; one's panels, run |
| `GET /clusters/:c/object?group=&kind=&ns=&name=` | an object as JSON (Secrets show their keys only) |

Updates: the engine looks for a newer release twice a day (`VIGIE_NO_UPDATE_CHECK=1` turns that off) and the panel
offers **Update**, which runs `vigie update`.

## Releasing

`cargo release patch --execute` (or minor, major) bumps the version, commits, tags `vX.Y.Z` and pushes. The tag
builds the binaries and the installer, makes the GitHub Release and publishes the crate to crates.io (trusted
publishing, no token in the repo).
