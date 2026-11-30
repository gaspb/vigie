# vigie: the user's Kubernetes clusters, Argo CD apps, metrics and logs

The user's clusters are added to vigie (`vigie ls`). Use vigie before kubectl: it picks the
right context, knows where Prometheus and Loki are, and puts what's wrong first.

- `vigie ls` · the clusters (name, stage, what each has). `-c <cluster>` picks one when there are several.
- `vigie status [-n ns,ns]` · what needs a look: nodes, failing pods and workloads, recent warnings, apps not synced or healthy.
- `vigie apps [--mine]` · Argo CD apps; the ones from the repo you're in come first (`--mine`: only those).
- `vigie why <app>` or `vigie why deploy/api -n ns` · start here for "why is X broken": Argo CD's status, failing
  pods, their last log lines (before the last crash), warnings. Then dig in with the rest.
- `vigie app <app>` · resources, sync and health of each, last operation.
- `vigie workloads [-n ns]`, `vigie pods [-n ns] [-l app=api]`, `vigie events [-n ns] [--name api] [-w]`
- `vigie logs <app | deploy/api -n ns | pod -n ns> [--since 15m] [--grep error] [--previous] [--history]` ·
  live from the pods; `--history` from Loki or VictoriaLogs (older lines, pods that are gone).
- `vigie promql '<query>' [--since 1h]` · last/min/max per series (`--json` for the points).
  Containers: `container_cpu_usage_seconds_total`, `container_memory_working_set_bytes` (labels namespace, pod, container).
- `vigie watch [<rev>]` · after you push: follows the commit (HEAD by default) to every non-prod cluster: CI checks,
  deployed by Argo CD, rolled out, healthy for 2 minutes. Exit 0 once it's live, 1 when it failed (the pod's problem
  and last log lines printed), 2 at `--timeout` (30m). Run it in the background after a push the user wants live;
  `--once` tells where it is now. `-c <cluster>` for a prod one.
- `vigie alerts` · what's alerting now: apps degraded or failing to sync, failing workloads, firing Prometheus alerts.
- `vigie dashboards` · the cluster's Grafana dashboards: all of Grafana's when it's connected (GRAFANA `connected` in
  `vigie ls`), else the ones provisioned in the cluster. `vigie dashboard "<title>" --for deploy/api -n ns` runs one
  with its variables filled for that workload (last value per series; `--json` for the points; tables for SQL panels).
- `vigie logql '<query>' [--since 1h]` · the log backend's language (LogQL for Loki, LogsQL for VictoriaLogs).
- `--json` on any command gives structured output.

Changing things: `vigie refresh <app>` (harmless: Argo CD compares with git again). `vigie sync <app>` and
`vigie restart deploy/x -n ns` change the cluster: do them only when the user asked. On a prod cluster they need
`--confirm <cluster>`; never add it on your own, ask the user first.

Never print or copy secrets' values. `vigie add <name>` adds a cluster from the user's kubeconfig (`vigie contexts`
lists them) and discovers what it has; `vigie discover` looks again.

When `vigie ls` shows no metrics or no logs backend for a cluster, look for an address of them the user can reach
directly before giving up: ingress hosts (`kubectl get ingress -A`), services exposed over a VPN or a mesh (NetBird,
Tailscale: often a `-nb`/`-ts` suffix or an annotation), internal DNS names the user mentions. Then
`vigie discover <cluster> --metrics-url <url>` (any Prometheus-compatible API) or `--logs-url <url>` (Loki or
VictoriaLogs): vigie checks the URL answers before keeping it, and keeps it over what discovery finds. Tell the user
which URL you set.

`vigie add` and `vigie discover` connect a cluster's Grafana by themselves when it isn't prod and its admin login can
be read: GRAFANA `connected` in `vigie ls`, all of Grafana's dashboards, every panel run by Grafana (ClickHouse,
Postgres… too). `found` means it wasn't: on prod, `vigie grafana-connect <cluster> --confirm <cluster>` (it makes a
Viewer service account `vigie` in that Grafana; only if the user asked). When
vigie can't read the admin login, it asks for the password in the terminal: let the user run it themselves, or take a
token they give you with `--token-stdin`. Grafana not found: `--url <its URL>`.
