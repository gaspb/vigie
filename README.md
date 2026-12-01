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
- **Your Grafana dashboards.** The dashboards provisioned in the cluster (kube-prometheus-stack's, your own
  ConfigMaps, grafana-operator's) run against its Prometheus, their variables filled for the workload you're looking
  at. Connect Grafana (`vigie grafana-connect <name>`, or **Connect Grafana** in the panel) and it's all of Grafana's
  dashboards, wherever they come from (files, git, its database), every panel run by Grafana: SQL ones too.
- **Alerts in herdr.** An app that degrades, a workload that starts failing, a Prometheus alert that fires: a toast in
  herdr (click it to open it), herdr's sound on prod, a count on the Dock icon. Optionally in the status bar, so it
  watches while the panel is closed. A Prometheus alert opens on what fires: since when, its summary and labels, its
  runbook, and the workload or pod its labels name.
- **Your repo's apps.** The Argo CD apps that deploy the repo you're in (by git remote, image or name) come first.
- **Your commit, followed to the cluster.** After a push, `vigie watch` (or the line under your repo's apps in the
  panel) follows it: CI checks (through `gh`), deployed by Argo CD (its git revision, or an image tagged with the
  commit), rolled out, then healthy for a while. A toast says when it's live or why it failed, and an agent that
  pushed gets the answer as its exit code.
- **Built for agents.** Every command takes `--json`; `vigie --skill` tells an agent how to use it. Changes (sync,
  restart) on a prod cluster need its name, and the guide tells agents never to add it on their own.
- **Light.** One binary, a small engine for the panel that stops when it's idle.

## Quick start

```sh
curl -LsSf https://github.com/gaspb/vigie/releases/latest/download/vigie-installer.sh | sh
vigie setup herdr         # the Clusters panel in herdr then  Ctrl+Shift+P > Clusters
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
vigie watch [<rev>] [--settle 2m] [--once]   follow a commit (HEAD) until it's live: exit 0, failed: 1
vigie alerts                           what alerts right now
vigie dashboards [--workloads]          the cluster's Grafana dashboards
vigie grafana-connect [<name>] [--url u] [--token-stdin] [--confirm name]   all of Grafana's, run by Grafana
vigie grafana-forget [<name>]           its token forgotten (and revoked in Grafana when it can)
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

- `[alerts]`: what raises an alert in herdr. Problems that start (not those already there), checked every minute.

  ```toml
  [alerts]
  enabled = true
  stages = ["stg", "staging", "preprod", "prod", "production"]   # this repo's apps alert on any stage
  sound = ["prod", "production"]                                  # herdr's sound too
  prometheus = true                                               # firing Prometheus alerts
  severity = "warning"                                            # from: info, warning, critical
  out_of_sync = true                                              # an auto-synced app left out of sync
  resolved = true                                                 # say when it's fixed
  mute = ["kube-system/*", "KubeSchedulerDown"]                   # namespace/name, name, alert name; * ends a prefix
  ```

  `alerts = false` under a cluster leaves it out.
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

- **Tree**: your clusters (stage colour, how many things need a look), then what you pinned, this repo's apps, the
  other Argo CD apps, and namespaces → workloads. A section with more than 8 entries starts closed and still shows
  what needs a look ("29 more, all fine"); click its header to open or close it. Right-click an app, a namespace or a
  workload to pin it to the top or hide it ("3 hidden" brings them back). The filter searches everything.
- **Views**: opening an app, a workload, logs or a dashboard replaces what's shown, with a breadcrumb back (Esc goes
  back one); Ctrl/Cmd+click or Shift+click opens it in a tab of its own. **Pin** (in the breadcrumb bar) keeps a view
  in the sidebar as it is, logs with their filter and range, a dashboard for its workload, a query.
- **Needs a look**: apps not synced or healthy, failing workloads and pods, the last hour's warnings, nodes.
- **App**: sync and health, the last sync, what's wrong (opened by itself when it isn't healthy), CPU and memory of
  its workloads, its resources by kind (workloads and kinds with a problem first; the rest closed when there are
  many; a workload opens it, anything else shows the object), its history. **Refresh**,
  **Sync**, **Ask agent**.

  ![](docs/app.png)

- **Workload**: CPU, memory and restarts, its pods (click for their logs, right-click to delete one), **the metrics it
  exposes itself** (click one to chart it: a rate for counters, p95 for histograms), events. **Logs**, **Restart**.
- **Logs**: merged from all the workload's pods, following; **History** asks Loki or VictoriaLogs instead. Terminal
  colors are taken out; long lines wrap (**Wrap** off: one line each, scrolling sideways). Click a line to read it
  whole below the list (JSON indented), select it or copy it. A filter, a time range.

  ![](docs/logs.png)

- **Grafana dashboards**: a workload lists the dashboards about a workload or a pod (kube-prometheus-stack's Compute
  Resources and Networking ones, or yours); one opens with its variables filled for it. **Dashboards** on a cluster
  lists them all. They're read from ConfigMaps labelled `grafana_dashboard` and grafana-operator's GrafanaDashboards,
  so no Grafana URL or token; Prometheus panels are shown, Loki ones aren't yet.

  Connected to Grafana, they're all of Grafana's and Grafana runs every panel (Prometheus, Loki, ClickHouse,
  Postgres…), variables included (an "All" one gets its values from its own query). Adding or discovering a cluster
  that isn't prod connects it by itself when Grafana's admin login can be read; on prod it's **Connect Grafana**
  (the name typed) or `vigie grafana-connect <name> --confirm <name>`. `vigie grafana-connect` finds
  Grafana in the cluster, reads its admin login where Grafana reads it (its pod's environment, often a Secret), makes a
  Viewer service account `vigie` and a token, and keeps only the token, in `tokens/<name>.grafana` next to the
  config file (mode 600). The admin password is used once and not kept. When vigie can't read it (no access to the
  Secret, or a password changed in Grafana since), it asks for it; `--token-stdin` takes a token you made instead.
  Connecting again replaces the token this machine made for that cluster (the old one is revoked), and `vigie rm`
  revokes it too. Text panels are shown as Grafana shows them (links open); a panel vigie doesn't draw (an alert
  list, a plugin's) says so. Requests to Grafana go through a port-forward (the API server's proxy drops the
  Authorization header), or to `--url`.

  ![](docs/dashboard.png)

- **Metrics / Logs queries**: PromQL or LogQL, charted.
- **Ask agent**: your question, and what goes along in parts you see and switch on or off: what vigie found, the
  crashed containers' last lines (on by default on local/dev/test clusters only), the alert or the commit's steps, a
  screenshot of the panel. It starts an agent in the herdr space of the repo behind it (the one its image is named
  after, then its Argo CD source), or here, or goes to an agent already running there. **Attach and keep looking**
  puts a view's part aside (kept across reloads and tabs): attach a workload, its logs, an alert, then ask once.
- **Alerts** (● in the header): what alerts now. **Show in the status bar** puts vigie beside herdr's status bar
  (in a copy of a shipped layout: herdr's are read-only), where it keeps watching with the panel closed.
- **No cluster yet**: the panel lists your kubeconfig's contexts; one click adds one, and discovery runs in the
  background.

## Engine: `vigie serve`

A local server for the panel, with the same config as the CLI. `vigie serve --ensure` starts it in the background if
it isn't running (one per user) and prints `{url, token, …}`; it stops after an hour without requests. It listens on
`127.0.0.1` on a random port; every request needs `Authorization: Bearer <token>` and a `Host` of `127.0.0.1:<port>`.
The token is in `~/.local/state/vigie/serve.json`, readable only by you.

| | |
| --- | --- |
| `GET /clusters?cwd=` · `POST /clusters` `{name, context?, stage?}` (discovers in the background: `discovering` on the cluster until done) · `DELETE /clusters/:c` · `POST /clusters/:c/discover` | |
| `GET /contexts` | the kubeconfig's contexts, and which are added |
| `GET /deploys?cwd=&rev=&settle=&cluster=` | where a commit of the repo at `cwd` is, in each app that deploys it (prod clusters only when named) |
| `GET /alerts?cwd=` | what alerts now in every cluster (`[alerts]`), each with a stable key; checked at most every 20 s |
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
offers **Update**, which runs `vigie update` right there (an error, if any, shows under it).

## Releasing

`cargo release patch --execute` (or minor, major) bumps the version, commits, tags `vX.Y.Z` and pushes. The tag
builds the binaries and the installer, makes the GitHub Release and publishes the crate to crates.io (trusted
publishing, no token in the repo).
