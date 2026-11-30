// The tabs' bodies: a cluster's overview, an app, a workload, logs, a query, an object, adding a cluster.
import { div } from "gpui-kit";
import { v_flex, h_flex, Input, TextView, Scrollbar } from "gpui-base";
import { barChart, lineChart, seriesCharts, fmt, tint, clock, grafanaUnit } from "./chart.js";
import { askBar } from "./ask.js";

export const RANGES = ["15m", "1h", "6h", "24h"];
const SINCE = ["5m", "15m", "1h", "6h", "24h"];

export function healthColor(t, h) {
  return { Healthy: t.ansi2, Synced: t.ansi2, Running: t.ansi2, Succeeded: t.ansi2, Completed: t.dim, Progressing: t.ansi4, Pending: t.ansi3,
    OutOfSync: t.ansi3, Missing: t.ansi3, Suspended: t.dim, Unknown: t.dim }[h] ?? t.ansi1;
}

export function stageColor(t, stage) {
  if (["local", "dev", "test"].includes(stage)) return t.ansi2;
  if (["prod", "production"].includes(stage)) return t.ansi1;
  if (["stg", "staging", "preprod"].includes(stage)) return t.ansi3;
  return t.ansi4;
}

/** Selectable text; herdr's text view keeps to one line, so each line gets its own. */
export function copyable(id, text) {
  const esc = (x) => x.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  const lines = String(text ?? "").split("\n");
  if (lines.length === 1) return TextView.html(id, esc(lines[0])).selectable(true);
  return v_flex().children(lines.map((l, i) => TextView.html(`${id}-${i}`, esc(l) || "&nbsp;").selectable(true)));
}

const chip = (t, text, color) => div().px(6).py(1).rounded(5).text_size(11).text_color(color).bg(tint(color, "1f")).child(text);

function section(t, title, children, right) {
  return v_flex().gap(2).pb(8)
    .child(h_flex().px(14).pt(14).pb(6).gap(8).items_center()
      .child(div().text_size(11).font_semibold().text_color(t.muted).child(title))
      .child(div().flex_1()).when(Boolean(right), (e) => e.child(right)))
    .children(children);
}

/** A clickable line in a section. */
function line(id, t, cells, onClick, onMenu) {
  return h_flex().id(id).mx(6).px(8).py(4).gap(10).items_center().rounded(6).text_size(12)
    .when(Boolean(onClick), (e) => e.cursor_pointer().hover((s) => s.bg(t.hover)).on_click((_e, cx) => onClick(cx)))
    .when(Boolean(onMenu), (e) => e.on_mouse_down("right", (ev, cx) => onMenu(ev, cx)))
    .children(cells.filter(Boolean));
}

const dimText = (t, text) => div().px(14).py(4).text_size(12).text_color(t.dim).child(text);

function errorBox(view, t, id, message) {
  return v_flex().m(10).p(10).gap(6).rounded(8).border_1().border_color(tint(t.ansi1, "88")).bg(tint(t.ansi1, "14")).text_size(12)
    .child(copyable(`${id}-m`, message))
    .child(h_flex().child(view.button(`${id}-copy`, "Copy", (cx) => view.copy(message, "the error", cx), { t })));
}

/** The confirm bar for an action on a cluster that isn't local: typed name on prod, a click elsewhere. */
function confirmBar(view, tab, t) {
  const a = tab.confirming;
  const c = view.cluster(tab.cluster);
  if (c?.prod) {
    return h_flex().h(40).flex_none().px(10).gap(8).items_center().bg(tint(t.ansi1, "14")).border_b(1).border_color(t.border).key_context("VigieConfirm")
      .child(div().text_size(12).text_color(t.ansi1).child(`${a.label} on ${tab.cluster} (prod)? Type its name and Enter:`))
      .child(h_flex().h(28).w(180).px(8).items_center().rounded(6).border_1().border_color(t.ansi1).child(Input.new(view.confirmInput).flex_1().h_full().text_size(12)))
      .child(view.button(`vigie-confirm-no-${tab.id}`, "Cancel", (cx) => { tab.confirming = null; cx.notify(); }, { t }));
  }
  return h_flex().h(40).flex_none().px(10).gap(8).items_center().bg(tint(t.ansi3, "14")).border_b(1).border_color(t.border)
    .child(div().text_size(12).text_color(t.foreground).child(`${a.label} on ${tab.cluster} (${c?.stage ?? "?"})?`))
    .child(view.button(`vigie-confirm-yes-${tab.id}`, a.label, (cx) => view.runConfirmed(tab, undefined, cx), { t, primary: true }))
    .child(view.button(`vigie-confirm-no-${tab.id}`, "Cancel", (cx) => { tab.confirming = null; cx.notify(); }, { t }));
}

/** Bars above a tab's body: confirm, ask. */
export function bars(view, tab, t) {
  return v_flex().flex_none()
    .when(Boolean(tab.confirming), (e) => e.child(confirmBar(view, tab, t)))
    .when(Boolean(tab.ask), (e) => e.child(askBar(view, tab, t)));
}

function toolbar(t, left, buttons) {
  return h_flex().min_h(44).flex_none().px(12).py(6).gap(8).items_center().flex_wrap().border_b(1).border_color(t.border)
    .children(left).child(div().flex_1()).children(buttons);
}

function seg(id, t, options, value, pick, label = (o) => o) {
  return h_flex().gap(2).p(2).rounded(7).bg(t.raised).flex_none()
    .children(options.map((o) => div().id(`${id}-${o}`).px(8).h(22).flex().items_center().rounded(5).text_size(11.5).cursor_pointer()
      .bg(o === value ? t.selected : t.raised).text_color(o === value ? t.foreground : t.muted)
      .on_click((_e, cx) => pick(o, cx)).child(label(o))));
}

/** `why`'s report: findings, then the containers' last words. */
function whyBox(view, tab, t, font) {
  const w = tab.why;
  if (!w) return null;
  if (w.loading) return dimText(t, "Looking at what's wrong…");
  if (w.error) return errorBox(view, t, `vigie-why-err-${tab.id}`, w.error);
  const r = w.report, mark = { error: ["✗", t.ansi1], warn: ["!", t.ansi3], info: ["·", t.dim] };
  return v_flex().mx(12).mt(10).p(10).gap(4).rounded(8).border_1().border_color(r.healthy ? t.border : tint(t.ansi1, "66")).bg(r.healthy ? t.raised : tint(t.ansi1, "0d"))
    .child(h_flex().gap(8).items_center()
      .child(div().text_size(12).font_semibold().child(r.healthy ? "Nothing wrong found" : "What's wrong"))
      .child(div().flex_1())
      .child(view.button(`vigie-why-copy-${tab.id}`, "Copy", (cx) => view.copy(w.text, "the report", cx), { t }))
      .child(view.button(`vigie-why-ask-${tab.id}`, "Ask agent", (cx) => view.ask(tab, cx), { t })))
    .children(r.findings.map((f, i) => h_flex().id(`vigie-why-${tab.id}-${i}`).gap(8).items_start().text_size(12)
      .child(div().w(10).flex_none().text_color(mark[f.level]?.[1] ?? t.dim).child(mark[f.level]?.[0] ?? "·"))
      .child(div().flex_1().min_w(0).child(copyable(`vigie-why-${tab.id}-${i}-t`, f.text)))))
    .children((r.logs ?? []).map((e, i) => v_flex().mt(6).gap(2)
      .child(div().text_size(11).text_color(t.muted).child(`${e.pod}/${e.container}${e.previous ? " · before its last restart" : ""}`))
      .child(v_flex().p(8).rounded(6).bg(t.background).font_family(font.font_family).text_size(11.5)
        .children(e.lines.map((l, k) => div().id(`vigie-why-${tab.id}-log-${i}-${k}`).cursor_pointer().hover((s) => s.text_color(t.accent))
          .on_click((_e, cx) => view.copy(l, "the line", cx)).child(l || " "))))));
}

// ── overview ─────────────────────────────────────────────────────────────

export function overviewBody(view, tab, t) {
  const d = view.state(tab.cluster), o = d.overview, c = view.cluster(tab.cluster);
  if (!o) return d.error ? errorBox(view, t, `vigie-ov-err-${tab.id}`, d.error) : dimText(t, "Loading…");
  const nodes = o.nodes ?? [], apps = o.apps ?? [];
  const ready = nodes.filter((n) => n.ready).length;
  const badApps = apps.filter((a) => a.sync !== "Synced" || a.health !== "Healthy");
  const ours = apps.filter((a) => a.ours);
  const caps = [
    c?.argocd ? "Argo CD ✓" : "no Argo CD",
    c?.metrics ? `metrics: ${c.metrics.split(" · ")[0]}` : "no metrics",
    c?.logs ? `logs: ${c.logs.split(" · ")[0]}` : "logs from pods",
  ].join(" · ");
  const appLine = (a, i, prefix) => line(`vigie-ov-${prefix}-${tab.id}-${i}`, t, [
    div().w(8).h(8).rounded(4).flex_none().bg(healthColor(t, a.health)),
    div().w(180).flex_none().truncate().font_semibold().child(a.name),
    chip(t, a.sync, healthColor(t, a.sync)), chip(t, a.health, healthColor(t, a.health)),
    div().flex_1().min_w(0).truncate().text_color(t.dim).text_size(11).child(a.operation?.phase === "Failed" ? `sync failed: ${a.operation.message ?? ""}` : (a.health_message ?? a.path ?? "")),
  ], (cx) => view.openApp(tab.cluster, a.namespace, a.name, cx));
  const problems = [
    ...badApps.map((a, i) => appLine(a, i, "bad")),
    ...(o.problem_workloads ?? []).map((w, i) => line(`vigie-ov-w-${tab.id}-${i}`, t, [
      div().w(8).flex_none().text_color(t.ansi1).child("✗"),
      div().w(180).flex_none().truncate().font_semibold().child(w.name),
      div().w(170).flex_none().truncate().text_size(11).text_color(t.dim).child(`${w.kind} · ${w.namespace}`),
      div().flex_1().min_w(0).truncate().text_color(t.ansi1).child(w.problems.join(" · ")),
    ], (cx) => view.openWorkload(tab.cluster, w.kind, w.namespace, w.name, cx))),
    ...(o.problem_pods ?? []).slice(0, 30).map((p, i) => line(`vigie-ov-p-${tab.id}-${i}`, t, [
      div().w(8).flex_none().text_color(t.ansi3).child("●"),
      div().w(180).flex_none().truncate().child(p.name),
      div().w(170).flex_none().text_size(11).text_color(t.dim).truncate().child(p.namespace),
      div().flex_1().min_w(0).truncate().text_color(t.muted).child(p.problem),
    ], (cx) => view.openPod(tab.cluster, p, cx)).tooltip(p.problem)),
  ];
  return v_flex().id(`vigie-ov-${tab.id}`).size_full().overflow_y_scroll().pb(16)
    .child(toolbar(t, [
      div().w(9).h(9).rounded(5).flex_none().bg(stageColor(t, c?.stage)),
      div().font_semibold().child(tab.cluster),
      div().text_size(11.5).text_color(t.dim).child(`${c?.stage ?? ""} · ${ready}/${nodes.length} nodes ready · ${o.workloads} workloads · ${o.pods} pods`),
    ], [
      view.button(`vigie-ov-promql-${tab.id}`, "Metrics", (cx) => view.openQuery(tab.cluster, "promql", cx), { t, disabled: !c?.metrics }),
      view.button(`vigie-ov-logql-${tab.id}`, "Logs", (cx) => view.openQuery(tab.cluster, "logql", cx), { t, disabled: !c?.logs }),
      view.button(`vigie-ov-dash-${tab.id}`, "Dashboards", (cx) => view.openDashboards(tab.cluster, cx), { t, disabled: !c?.metrics }),
      view.button(`vigie-ov-disc-${tab.id}`, "Discover again", (cx) => view.rediscover(tab.cluster, cx), { t }),
      view.button(`vigie-ov-reload-${tab.id}`, "↻", (cx) => view.loadOverview(tab.cluster, cx), { t }),
    ]))
    .child(div().px(14).pt(8).text_size(11).text_color(t.dim).child(caps))
    .child(section(t, problems.length ? `Needs a look · ${problems.length}` : "Needs a look", problems.length ? problems
      : [dimText(t, `All good: ${apps.length ? `${apps.length} apps synced and healthy, ` : ""}no failing workload or pod.`)]))
    .when(ours.length > 0, (e) => e.child(section(t, `This repo's apps · ${ours.length}`, ours.map((a, i) => appLine(a, i, "ours")))))
    .when((o.warnings ?? []).length > 0, (e) => e.child(section(t, "Warnings · last hour", o.warnings.slice(0, 20).map((w, i) => line(`vigie-ov-ev-${tab.id}-${i}`, t, [
      div().w(34).flex_none().text_size(11).text_color(t.dim).child(w.age),
      div().w(200).flex_none().truncate().child(w.object),
      div().w(110).flex_none().truncate().text_color(t.ansi3).child(`${w.reason}${w.count > 1 ? ` ×${w.count}` : ""}`),
      div().flex_1().min_w(0).truncate().text_color(t.muted).child(w.message),
    ], (cx) => view.copy(w.message, "the message", cx)).tooltip(w.message)))))
    .child(section(t, `Nodes · ${nodes.length}`, nodes.map((n, i) => line(`vigie-ov-n-${tab.id}-${i}`, t, [
      div().w(8).h(8).rounded(4).flex_none().bg(n.ready ? t.ansi2 : t.ansi1),
      div().w(220).flex_none().truncate().child(n.name),
      div().w(120).flex_none().text_size(11).text_color(t.dim).child(n.roles.join(", ") || "worker"),
      div().w(160).flex_none().text_size(11).text_color(t.dim).child(`${n.cpu ?? "?"} cpu · ${n.memory ?? "?"}`),
      div().flex_1().min_w(0).truncate().text_color(n.problems.length ? t.ansi1 : t.dim).child(n.problems.join(", ") || n.version),
    ]))));
}

// ── app ──────────────────────────────────────────────────────────────────

const WORKLOAD_KINDS = ["Deployment", "StatefulSet", "DaemonSet", "CronJob"];

/** Every workload's metrics came back empty (none of its pods ever ran): no charts to show. */
function noUsage(tab, workloads) {
  return workloads.every((r) => {
    const m = tab.metrics?.[`${r.kind}/${r.namespace}/${r.name}`];
    return m && !m.error && Array.isArray(m.cpu) && !m.cpu.length && Array.isArray(m.memory) && !m.memory.length;
  });
}

export function appBody(view, tab, t) {
  const d = tab.detail, font = view.font();
  if (!d) return tab.error ? errorBox(view, t, `vigie-app-err-${tab.id}`, tab.error) : dimText(t, "Loading…");
  const a = d.app, c = view.cluster(tab.cluster);
  const op = a.operation;
  const workloads = d.resources.filter((r) => WORKLOAD_KINDS.includes(r.kind) && r.kind !== "CronJob").slice(0, 3);
  return v_flex().size_full().min_h(0)
    .child(toolbar(t, [
      div().font_semibold().child(a.name),
      chip(t, a.sync, healthColor(t, a.sync)), chip(t, a.health, healthColor(t, a.health)),
      a.ours && chip(t, `this repo · ${a.ours}`, t.accent),
      div().text_size(11).text_color(t.dim).child(`${a.auto_sync ? "auto-sync" : "manual sync"} · ${(a.revision ?? "").slice(0, 8)}`),
    ].filter(Boolean), [
      view.button(`vigie-app-refresh-${tab.id}`, "Refresh", (cx) => view.appAction(tab, "refresh", cx), { t }),
      view.button(`vigie-app-sync-${tab.id}`, "Sync", (cx) => view.confirm(tab, "Sync", (confirm, cx) => view.appAction(tab, "sync", cx, confirm), cx), { t, primary: a.sync !== "Synced" }),
      view.button(`vigie-app-why-${tab.id}`, "Why?", (cx) => view.loadWhy(tab, cx), { t }),
      view.button(`vigie-app-ask-${tab.id}`, "Ask agent", (cx) => view.ask(tab, cx), { t }),
      view.button(`vigie-app-reload-${tab.id}`, "↻", (cx) => view.loadApp(tab, cx), { t }),
    ]))
    .child(bars(view, tab, t))
    .child(v_flex().id(`vigie-app-body-${tab.id}`).flex_1().min_h(0).overflow_y_scroll().pb(16)
      .child(h_flex().px(14).pt(8).gap(6).text_size(11.5).text_color(t.dim)
        .child(div().id(`vigie-app-src-${tab.id}`).truncate().cursor_pointer().hover((s) => s.text_color(t.foreground))
          .on_click((_e, cx) => view.copy(a.sources[0] ?? "", "the source", cx))
          .child(`${a.sources[0] ?? ""} ${a.path ?? ""} @ ${a.target_revision ?? ""} → ${a.destination ?? ""}`)))
      .when(Boolean(op), (e) => e.child(h_flex().px(14).pt(4).gap(6).text_size(11.5)
        .child(div().text_color(healthColor(t, op.phase === "Succeeded" ? "Healthy" : op.phase === "Running" ? "Progressing" : "Degraded")).child(`last sync ${String(op.phase ?? "").toLowerCase()}`))
        .child(div().flex_1().min_w(0).truncate().text_color(t.dim).child(op.message ?? ""))))
      .child(whyBox(view, tab, t, font) ?? div())
      .when(Boolean(c?.metrics) && workloads.length > 0 && !noUsage(tab, workloads), (e) => e.child(section(t, "Usage · last hour", [
        h_flex().px(12).gap(10).children(workloads.map((r, i) => {
          const m = tab.metrics?.[`${r.kind}/${r.namespace}/${r.name}`];
          return v_flex().flex_1().min_w(0).gap(6)
            .child(barChart(`vigie-app-cpu-${tab.id}-${i}`, m?.cpu?.error ? null : m?.cpu, { t, title: `${r.name} · CPU`, format: fmt.cores, height: 40, error: m?.cpu?.error ?? m?.error, onClick: (cx) => view.openWorkload(tab.cluster, r.kind, r.namespace, r.name, cx) }))
            .child(barChart(`vigie-app-mem-${tab.id}-${i}`, m?.memory?.error ? null : m?.memory, { t, title: `${r.name} · memory`, format: fmt.bytes, height: 40, color: t.ansi5, error: m?.memory?.error }));
        })),
      ])))
      .child(section(t, `Resources · ${d.resources.length}`, resourceGroups(view, tab, t, d.resources, a)))
      .when(d.history.length > 0, (e) => e.child(section(t, "History", d.history.slice(0, 8).map((h, i) => line(`vigie-app-hist-${tab.id}-${i}`, t, [
        div().w(40).flex_none().text_color(t.dim).child(`#${h.id}`),
        div().w(90).flex_none().font_family(font.font_family).child(String(h.revision ?? "").slice(0, 8)),
        div().flex_1().text_color(t.dim).child(h.deployed_at ?? ""),
      ], (cx) => view.copy(h.revision ?? "", "the revision", cx)))))));
}

const resourceBad = (r) => (r.health && !["Healthy", "Suspended"].includes(r.health)) || (r.status && r.status !== "Synced");

/** An app's resources by kind: workloads first, then kinds with a problem; a kind with nothing
 *  wrong starts closed when the app has many resources. */
function resourceGroups(view, tab, t, resources, a) {
  const kinds = new Map();
  for (const r of resources) kinds.set(r.kind, [...(kinds.get(r.kind) ?? []), r]);
  const rank = ([kind, rs]) => (WORKLOAD_KINDS.includes(kind) ? 0 : rs.some(resourceBad) ? 1 : 2);
  const groups = [...kinds.entries()].sort((x, y) => rank(x) - rank(y) || x[0].localeCompare(y[0]));
  tab.groups ??= {};
  const rows = [];
  groups.forEach(([kind, rs], g) => {
    const bad = rs.filter(resourceBad).length;
    const open = tab.groups[kind] ?? (resources.length <= 12 || rank([kind, rs]) < 2);
    rows.push(h_flex().id(`vigie-app-kind-${tab.id}-${g}`).mx(6).px(8).py(3).gap(6).items_center().rounded(6).text_size(11.5).cursor_pointer()
      .hover((s) => s.bg(t.hover)).on_click((_e, cx) => { tab.groups[kind] = !open; cx.notify(); })
      .child(div().w(10).text_size(9).text_color(t.dim).child(open ? "▾" : "▸"))
      .child(div().text_color(t.muted).font_semibold().child(kind))
      .child(div().text_color(t.dim).child(String(rs.length)))
      .when(bad > 0, (e) => e.child(div().text_color(t.ansi1).child(`${bad} ✗`))));
    if (!open) return;
    rs.forEach((r, i) => rows.push(line(`vigie-app-res-${tab.id}-${g}-${i}`, t, [
      div().w(18).flex_none(),
      div().w(8).h(8).rounded(4).flex_none().bg(r.health ? healthColor(t, r.health) : resourceBad(r) ? t.ansi3 : t.border),
      div().w(300).flex_none().truncate().child(r.name),
      r.status ? chip(t, r.status, healthColor(t, r.status)) : div().w(0),
      div().flex_1().min_w(0).truncate().text_color(t.dim).child(r.message ?? r.health ?? ""),
    ], (cx) => WORKLOAD_KINDS.includes(r.kind)
      ? view.openWorkload(tab.cluster, r.kind, r.namespace ?? a.destination, r.name, cx)
      : view.openObject(tab.cluster, r.group ?? "", r.kind, r.namespace, r.name, cx))));
  });
  return rows;
}

// ── workload ─────────────────────────────────────────────────────────────

export function workloadBody(view, tab, t) {
  const d = tab.detail, font = view.font();
  if (!d) return tab.error ? errorBox(view, t, `vigie-wl-err-${tab.id}`, tab.error) : dimText(t, "Loading…");
  const w = d.workload, c = view.cluster(tab.cluster), m = tab.metrics;
  const own = m?.own_metrics ?? [];
  const range = tab.range ?? "1h";
  const dashes = (view.state(tab.cluster).dashboards?.list ?? []).filter((x) => x.scope === "workload" || x.scope === "pod");
  return v_flex().size_full().min_h(0)
    .child(toolbar(t, [
      chip(t, w.kind, t.muted),
      div().font_semibold().child(w.name),
      div().text_size(11.5).text_color(t.dim).child(`${w.namespace} · ${w.kind === "CronJob" ? `${w.ready} active` : `${w.ready}/${w.desired} ready`} · ${w.age}`),
      w.problems.length > 0 && div().text_size(11.5).text_color(t.ansi1).truncate().child(w.problems.join(" · ")),
    ].filter(Boolean), [
      view.button(`vigie-wl-logs-${tab.id}`, "Logs", (cx) => view.openLogs(tab.cluster, w.kind, w.namespace, w.name, null, cx), { t, primary: true }),
      w.kind !== "CronJob" && view.button(`vigie-wl-restart-${tab.id}`, "Restart", (cx) => view.confirm(tab, "Restart", (confirm, cx) => view.restart(tab, confirm, cx), cx), { t }),
      view.button(`vigie-wl-why-${tab.id}`, "Why?", (cx) => view.loadWhy(tab, cx), { t }),
      view.button(`vigie-wl-ask-${tab.id}`, "Ask agent", (cx) => view.ask(tab, cx), { t }),
      view.button(`vigie-wl-reload-${tab.id}`, "↻", (cx) => view.loadWorkload(tab, cx, true), { t }),
    ].filter(Boolean)))
    .child(bars(view, tab, t))
    .child(v_flex().id(`vigie-wl-body-${tab.id}`).flex_1().min_h(0).overflow_y_scroll().pb(16)
      .child(div().px(14).pt(8).text_size(11).text_color(t.dim).truncate().child(w.images.join(" · ")))
      .child(whyBox(view, tab, t, font) ?? div())
      .when(Boolean(c?.metrics), (e) => e.child(section(t, "Usage", [
        h_flex().px(12).gap(10)
          .child(div().flex_1().min_w(0).child(barChart(`vigie-wl-cpu-${tab.id}`, m?.cpu?.error ? null : m?.cpu, { t, title: "CPU", format: fmt.cores, error: m?.error ?? m?.cpu?.error })))
          .child(div().flex_1().min_w(0).child(barChart(`vigie-wl-mem-${tab.id}`, m?.memory?.error ? null : m?.memory, { t, title: "Memory", format: fmt.bytes, color: t.ansi5, error: m?.memory?.error })))
          .child(div().flex_1().min_w(0).child(barChart(`vigie-wl-rs-${tab.id}`, m?.restarts?.error ? null : m?.restarts, { t, title: "Restarts (per 10m)", format: fmt.num, color: t.ansi1, error: m?.restarts?.error }))),
        ...(tab.charts ?? []).map((ch, i) => div().px(12).pt(8).child(barChart(`vigie-wl-own-${tab.id}-${i}`, ch.series?.[0]?.points ?? (ch.error ? null : ch.series ? [] : null), {
          t, title: ch.name, note: ch.query, format: fmt.guess(ch.query), color: t.ansi6, error: ch.error,
          onClick: (cx) => view.openQuery(tab.cluster, "promql", cx, ch.query),
        }))),
      ], seg(`vigie-wl-range-${tab.id}`, t, RANGES, range, (r, cx) => { tab.range = r; view.loadMetrics(tab, cx); }))))
      .child(section(t, `Pods · ${d.pods.length}`, d.pods.length ? d.pods.map((p, i) => line(`vigie-wl-pod-${tab.id}-${i}`, t, [
        div().w(8).h(8).rounded(4).flex_none().bg(p.problem ? (p.status === "Running" ? t.ansi3 : t.ansi1) : t.ansi2),
        div().w(240).flex_none().truncate().font_family(font.font_family).text_size(11.5).child(p.name),
        div().w(130).flex_none().truncate().text_color(healthColor(t, p.status)).child(p.status),
        div().w(36).flex_none().text_color(t.dim).child(p.ready),
        div().w(110).flex_none().text_color(p.restarts ? t.ansi3 : t.dim).child(p.last_restart ? `${p.restarts}↻ ${p.last_restart} ago` : `${p.restarts}↻`),
        div().w(40).flex_none().text_color(t.dim).child(p.age),
        div().flex_1().min_w(0).truncate().text_color(p.problem ? t.ansi1 : t.dim).child(p.problem ?? p.node ?? ""),
      ], (cx) => view.openLogs(tab.cluster, w.kind, w.namespace, w.name, p.name, cx), (ev, cx) => view.podMenu(tab, p, ev, cx)).when(Boolean(p.problem), (e) => e.tooltip(p.problem)))
        : [dimText(t, "No pod.")]))
      .when(own.length > 0, (e) => e.child(section(t, `Its own metrics · ${own.length}`, [
        h_flex().px(14).gap(6).flex_wrap().children(own.slice(0, 80).map((x, i) => {
          const on = (tab.charts ?? []).some((ch) => ch.name === x.name);
          return div().id(`vigie-wl-metric-${tab.id}-${i}`).px(8).py(2).rounded(5).text_size(11.5).cursor_pointer()
            .bg(on ? tint(t.accent, "26") : t.raised).text_color(on ? t.accent : x.runtime ? t.dim : t.muted).hover((s) => s.bg(t.hover))
            .tooltip(x.query).on_click((_e, cx) => view.toggleChart(tab, x, cx)).child(x.name);
        })),
      ])))
      .when(Boolean(c?.metrics) && dashes.length > 0, (e) => e.child(section(t, `Grafana dashboards · ${dashes.length}`, [
        h_flex().px(14).gap(6).flex_wrap().children(dashes.map((x, i) => div().id(`vigie-wl-dash-${tab.id}-${i}`).px(8).py(2).rounded(5).text_size(11.5).cursor_pointer()
          .bg(t.raised).text_color(t.muted).hover((s) => s.bg(t.hover).text_color(t.foreground))
          .on_click((_e, cx) => view.openDashboard(tab.cluster, x, { namespace: w.namespace, kind: w.kind, name: w.name }, cx)).child(x.title))),
      ])))
      .when(d.events.length > 0, (e) => e.child(section(t, "Events", d.events.slice(0, 20).map((ev, i) => line(`vigie-wl-ev-${tab.id}-${i}`, t, [
        div().w(34).flex_none().text_size(11).text_color(t.dim).child(ev.age),
        div().w(120).flex_none().truncate().text_color(ev.warning ? t.ansi3 : t.dim).child(`${ev.reason}${ev.count > 1 ? ` ×${ev.count}` : ""}`),
        div().flex_1().min_w(0).truncate().text_color(t.muted).child(`${ev.object} · ${ev.message}`),
      ], (cx) => view.copy(ev.message, "the message", cx)).tooltip(ev.message))))));
}

// ── logs ─────────────────────────────────────────────────────────────────

const lineColor = (t, l) => (/\b(error|fatal|panic|exception|fail(ed|ure)?)\b/i.test(l) ? t.ansi1 : /\bwarn(ing)?\b/i.test(l) ? t.ansi3 : t.foreground);

/** A line as indented JSON when it is JSON (a structured logger's), else as it is. */
function readable(line) {
  const at = line.indexOf("{");
  if (at < 0) return line;
  try { return (at ? line.slice(0, at) + "\n" : "") + JSON.stringify(JSON.parse(line.slice(at)), null, 2); } catch { return line; }
}

export function logsBody(view, tab, t) {
  const font = view.font(), c = view.cluster(tab.cluster), lines = tab.lines ?? [];
  const pods = [...new Set(lines.map((l) => l.pod))];
  const palette = [t.ansi4, t.ansi5, t.ansi6, t.ansi2, t.ansi3];
  const podColor = (p) => palette[Math.max(0, pods.indexOf(p)) % palette.length];
  const showPod = pods.length > 1 || lines.some((l) => l.container && l.container !== lines[0]?.container);
  // Pods of one workload differ by their last part: `api-58d5c57859-bzrc5` shows as `…bzrc5`.
  const podLabel = (p) => (pods.length > 1 && p?.includes("-") ? `…${p.split("-").pop()}` : p ?? "");
  const podW = pods.length > 1 ? 70 : 170, size = Math.max(11, font.font_size - 1);
  const label = (l) => div().w(podW).flex_none().truncate().text_color(podColor(l.pod)).child(l.container && pods.length <= 1 ? l.container : podLabel(l.pod));
  // The picked line is kept by what it is: refreshing while following shifts the lines.
  const same = (a, b) => Boolean(a && b) && a.ts === b.ts && a.pod === b.pod && a.line === b.line;
  const pick = (i, cx) => { tab.sel = same(tab.sel, lines[i]) ? null : lines[i]; cx.notify(); };
  const sel = tab.sel && lines.find((l) => same(l, tab.sel)) ? tab.sel : null;
  const isSel = (l) => same(sel, l);
  const older = tab.source === "backend" && tab.older && lines.length > 0 && div().id(`vigie-logs-older-${tab.id}`).px(10).py(4).text_size(11.5).text_color(t.accent).cursor_pointer()
    .hover((s) => s.bg(t.hover)).on_click((_e, cx) => view.loadOlder(tab, cx)).child(tab.loadingOlder ? "Loading older lines…" : `Load older (before ${clock(Number(lines[0].ts) / 1e9, true)})`);
  // One list for both: wrapped lines, or one line each with the area scrolling sideways.
  const from = tab.follow ? Math.max(0, lines.length - 1000) : Math.max(0, lines.length - 5000);
  const list = div().id(`vigie-logs-${tab.id}`).size_full().when(tab.wrap, (e) => e.overflow_y_scroll()).when(!tab.wrap, (e) => e.overflow_scrollbar())
    .track_scroll(tab.wrapScroll).font_family(font.font_family).text_size(size)
    .when(Boolean(older) && from === 0, (e) => e.child(older))
    .children(lines.slice(from).map((l, k) => {
      const i = from + k;
      return h_flex().id(`vigie-logw-${tab.id}-${i}`).px(10).py(1).gap(10).items_start().cursor_pointer()
        .bg(isSel(l) ? t.selected : t.background).hover((s) => s.bg(t.hover)).on_click((_e, cx) => pick(i, cx))
        .when(showPod, (e) => e.child(label(l)))
        .child(tab.wrap
          ? div().flex_1().min_w(0).text_color(lineColor(t, l.line)).child(l.line || " ")
          : div().flex_none().whitespace_nowrap().text_color(lineColor(t, l.line)).child(l.line || " "));
    }));
  const detail = sel && v_flex().id(`vigie-logsel-${tab.id}`).max_h(240).flex_none().overflow_y_scroll().border_t(1).border_color(t.border).p(10).gap(6)
    .child(h_flex().gap(8).items_center().text_size(11).text_color(t.dim)
      .child(div().flex_1().min_w(0).truncate().child([sel.pod, sel.container, sel.ts].filter(Boolean).join(" · ")))
      .child(view.button(`vigie-logsel-copy-${tab.id}`, "Copy", (cx) => view.copy(sel.line, "the line", cx), { t }))
      .child(view.button(`vigie-logsel-close-${tab.id}`, "✕", (cx) => { tab.sel = null; cx.notify(); }, { t })))
    .child(v_flex().font_family(font.font_family).text_size(size).text_color(lineColor(t, sel.line)).child(copyable(`vigie-logsel-text-${tab.id}`, readable(sel.line))));
  return v_flex().size_full().min_h(0)
    .child(toolbar(t, [
      div().font_semibold().child(tab.pod ?? `${tab.wkind}/${tab.name}`),
      div().text_size(11.5).text_color(t.dim).child(tab.ns),
      seg(`vigie-logs-src-${tab.id}`, t, c?.logs ? ["pods", "backend"] : ["pods"], tab.source, (s, cx) => { tab.source = s; tab.sel = null; view.loadLogs(tab, cx); },
        (s) => (s === "pods" ? "Pods · now" : `${backendName(c.logs)} · history`)),
      seg(`vigie-logs-since-${tab.id}`, t, tab.source === "backend" ? [...SINCE, "7d"] : SINCE, tab.since, (s, cx) => { tab.since = s; tab.sel = null; view.loadLogs(tab, cx); }),
      h_flex().h(28).w(140).px(8).items_center().rounded(6).border_1().border_color(t.border).key_context("VigieGrep")
        .child(Input.new(tab.grepInput).flex_1().h_full().text_size(12)),
    ], [
      view.button(`vigie-logs-wrap-${tab.id}`, tab.wrap ? "Wrap ✓" : "Wrap", (cx) => { tab.wrap = !tab.wrap; view.followEnd(tab); cx.notify(); }, { t }),
      view.button(`vigie-logs-follow-${tab.id}`, tab.follow ? "● Following" : "Follow", (cx) => { tab.follow = !tab.follow; if (tab.follow) view.loadLogs(tab, cx); cx.notify(); }, { t, color: tab.follow ? t.ansi2 : undefined }),
      view.button(`vigie-logs-copy-${tab.id}`, "Copy", (cx) => view.copy(lines.map((l) => (showPod ? `${l.pod} ${l.line}` : l.line)).join("\n"), `${lines.length} lines`, cx), { t }),
      view.button(`vigie-logs-ask-${tab.id}`, "Ask agent", (cx) => view.ask(tab, cx), { t }),
    ]))
    .child(bars(view, tab, t))
    .when(Boolean(tab.error), (e) => e.child(errorBox(view, t, `vigie-logs-err-${tab.id}`, tab.error)))
    .when(!tab.error && !lines.length, (e) => e.child(dimText(t, tab.loading ? "Loading…" : "No lines.")))
    .when(lines.length > 0, (e) => e.child(div().flex_1().min_h(0).relative().child(list).child(Scrollbar.vertical(`vigie-logs-${tab.id}`).absolute().inset_0())))
    .when(Boolean(detail), (e) => e.child(detail))
    .child(h_flex().h(26).flex_none().px(10).gap(10).items_center().border_t(1).border_color(t.border).text_size(11).text_color(t.dim)
      .child(`${lines.length} lines`)
      .child(div().flex_1().min_w(0).truncate().child(tab.source === "pods"
        ? `${pods.length} pod${pods.length === 1 ? "" : "s"} · current containers`
        : `${backendName(c?.logs)} · ${tab.query ?? ""}`))
      .child(tab.loadedAt ? `updated ${clock(tab.loadedAt / 1000)}` : ""));
}

const backendName = (desc) => ({ loki: "Loki", victorialogs: "VictoriaLogs" })[String(desc ?? "").split(" · ")[0]] ?? "the log backend";

// ── query ────────────────────────────────────────────────────────────────

const PROM_EXAMPLES = [
  'sum by (namespace) (rate(container_cpu_usage_seconds_total{container!=""}[5m]))',
  'topk(10, sum by (pod) (container_memory_working_set_bytes{container!=""}))',
  "sum by (namespace) (increase(kube_pod_container_status_restarts_total[1h])) > 0",
];

export function queryBody(view, tab, t) {
  const font = view.font(), r = tab.result;
  const examples = tab.lang === "promql" ? PROM_EXAMPLES : ['{namespace="default"} |~ "(?i)error"'];
  return v_flex().size_full().min_h(0)
    .child(toolbar(t, [
      seg(`vigie-q-lang-${tab.id}`, t, ["promql", "logql"], tab.lang, (l, cx) => { tab.lang = l; tab.result = null; cx.notify(); }, (l) => (l === "promql" ? "Metrics" : "Logs")),
      h_flex().h(30).flex_1().min_w(240).px(8).items_center().rounded(6).border_1().border_color(t.border).font_family(font.font_family).key_context("VigieQuery")
        .child(Input.new(tab.inputState).flex_1().h_full().text_size(12)),
      seg(`vigie-q-range-${tab.id}`, t, RANGES, tab.range, (x, cx) => { tab.range = x; view.runQuery(tab, cx); }),
    ], [
      view.button(`vigie-q-run-${tab.id}`, tab.running ? "Running…" : "▶ Run", (cx) => view.runQuery(tab, cx), { t, primary: true, disabled: tab.running }),
      view.button(`vigie-q-ask-${tab.id}`, "Ask agent", (cx) => view.ask(tab, cx), { t }),
    ]))
    .child(bars(view, tab, t))
    .child(v_flex().id(`vigie-q-body-${tab.id}`).flex_1().min_h(0).overflow_y_scroll().pb(16)
      .when(Boolean(r?.error), (e) => e.child(errorBox(view, t, `vigie-q-err-${tab.id}`, r.error)))
      .when(!r, (e) => e.child(section(t, "Examples", examples.map((x, i) => line(`vigie-q-ex-${tab.id}-${i}`, t, [
        div().flex_1().min_w(0).truncate().font_family(font.font_family).text_color(t.muted).child(x),
      ], (cx) => { tab.inputState.set_value(x); view.runQuery(tab, cx); })))))
      .when(Boolean(r?.series), (e) => e.child(section(t, `${r.series.length} series${r.series.length > 8 ? " · the first 8" : ""}`, r.series.length
        ? [v_flex().px(12).gap(8).children(seriesCharts(`vigie-q-${tab.id}`, r.series, { t, format: fmt.guess(r.query), max: 8 }))]
        : [dimText(t, "No data.")])))
      .when(Boolean(r?.lines), (e) => e.child(section(t, `${r.lines.length} lines`, [
        v_flex().px(12).font_family(font.font_family).text_size(11.5).children(r.lines.slice(0, 500).map((l, i) =>
          h_flex().id(`vigie-q-l-${tab.id}-${i}`).gap(10).py(1).hover((s) => s.bg(t.hover)).cursor_pointer()
            .on_click((_e, cx) => view.copy(l.line, "the line", cx))
            .child(div().w(44).flex_none().text_color(t.dim).child(clock(Number(l.ts) / 1e9)))
            .child(div().w(160).flex_none().truncate().text_color(t.ansi4).child(l.labels?.pod ?? l.labels?.["kubernetes.pod_name"] ?? ""))
            .child(div().flex_1().min_w(0).truncate().text_color(lineColor(t, l.line)).child(l.line)))),
      ]))));
}

// ── object, add, help ────────────────────────────────────────────────────

export function objectBody(view, tab, t) {
  const font = view.font();
  if (!tab.object) return tab.error ? errorBox(view, t, `vigie-obj-err-${tab.id}`, tab.error) : dimText(t, "Loading…");
  const text = JSON.stringify(tab.object, null, 2);
  return v_flex().size_full().min_h(0)
    .child(toolbar(t, [div().font_semibold().child(`${tab.okind}/${tab.name}`), div().text_size(11.5).text_color(t.dim).child(tab.ns ?? "")],
      [view.button(`vigie-obj-copy-${tab.id}`, "Copy JSON", (cx) => view.copy(text, "the object", cx), { t })]))
    .child(v_flex().id(`vigie-obj-${tab.id}`).flex_1().min_h(0).overflow_y_scroll().p(12).font_family(font.font_family).text_size(11.5)
      .child(copyable(`vigie-obj-text-${tab.id}`, text)));
}

const LABELS_LAST = ["alertname", "severity", "prometheus", "job", "endpoint", "service", "instance", "uid"];

function ago(iso) {
  const s = Math.max(0, (Date.now() - Date.parse(iso)) / 1000);
  if (!Number.isFinite(s)) return "";
  return s >= 86400 ? `${Math.floor(s / 86400)}d` : s >= 3600 ? `${Math.floor(s / 3600)}h` : s >= 60 ? `${Math.floor(s / 60)}m` : `${Math.floor(s)}s`;
}

export function alertBody(view, tab, t) {
  const live = view.liveAlert(tab);
  if (live) { tab.instances = live.instances ?? tab.instances; tab.severity = live.severity ?? tab.severity; }
  const resolved = Boolean(view.alerts) && !live;
  const list = tab.instances ?? [];
  const sevColor = ["critical", "error", "page"].includes(tab.severity) ? t.ansi1 : t.ansi3;
  const instance = (x, i) => {
    const l = x.labels ?? {}, a = x.annotations ?? {};
    const text = a.description ?? a.message ?? "";
    const labels = Object.entries(l).filter(([k]) => !LABELS_LAST.includes(k)).concat(Object.entries(l).filter(([k]) => LABELS_LAST.includes(k) && k !== "alertname"));
    const runbook = a.runbook_url ?? a.runbook;
    const target = view.labeled(tab.cluster, l);
    const id = `vigie-alert-${tab.id}-${i}`;
    return v_flex().mx(10).mt(10).p(10).gap(6).rounded(8).border_1().border_color(t.border)
      .child(h_flex().gap(8).items_center().text_size(12)
        .child(div().font_semibold().flex_1().min_w(0).truncate().child(a.summary ?? l.pod ?? l.instance ?? tab.alertname))
        .when(Boolean(x.active_at), (e) => e.child(div().text_color(t.dim).flex_none().child(`for ${ago(x.active_at)}`)))
        .when(x.value != null && x.value !== "", (e) => e.child(div().text_color(t.dim).flex_none().child(`value ${fmt.num(Number(x.value))}`))))
      .when(Boolean(text) && text !== a.summary, (e) => e.child(div().text_size(12).text_color(t.muted).child(copyable(`${id}-d`, text))))
      .child(h_flex().gap(4).flex_wrap().children(labels.map(([k, v]) => div().px(6).py(1).rounded(5).text_size(11).bg(t.raised)
        .child(div().flex().child(div().text_color(t.dim).child(`${k}=`)).child(div().text_color(t.foreground).child(String(v)))))))
      .child(h_flex().gap(6)
        .when(Boolean(target), (e) => e.child(view.button(`${id}-open`, `Open ${target?.name}`, (cx) => target.open(cx), { t })))
        .when(Boolean(runbook), (e) => e.child(view.button(`${id}-rb`, "Copy runbook link", (cx) => view.copy(runbook, "the runbook link", cx), { t })))
        .child(view.button(`${id}-copy`, "Copy", (cx) => view.copy(JSON.stringify(x, null, 2), "the alert", cx), { t })));
  };
  return v_flex().size_full().min_h(0)
    .child(toolbar(t, [div().font_semibold().child(tab.alertname), chip(t, tab.severity ?? "warning", sevColor),
      div().text_size(11.5).text_color(t.dim).child(tab.ns ? `in ${tab.ns}` : "")],
      [resolved ? chip(t, "resolved", t.ansi2) : div().text_size(11.5).text_color(t.dim).child(`${list.length} firing`)]))
    .child(v_flex().id(`vigie-alert-${tab.id}`).flex_1().min_h(0).overflow_y_scroll().pb(14)
      .children(list.length ? list.map(instance) : [dimText(t, view.alerts ? "No details for this alert." : "Checking…")]));
}

/** `arn:aws:eks:eu-west-1:1:cluster/prod-main` → prod-main; `gke_acme_europe-west1_stg` → stg. */
export function shortName(context) {
  if (context.includes("cluster/")) return context.split("cluster/").pop();
  if (context.startsWith("gke_")) return context.split("_").pop();
  return context.replace(/^(kind|k3d)-/, "");
}

export function addBody(view, tab, t) {
  const list = tab.contexts;
  return v_flex().id(`vigie-add-${tab.id}`).size_full().overflow_y_scroll().pb(16)
    .child(toolbar(t, [div().font_semibold().child("Add a cluster")], [view.button(`vigie-add-reload-${tab.id}`, "↻", (cx) => view.loadContexts(tab, cx), { t })]))
    .child(div().px(14).pt(10).text_size(12).text_color(t.muted)
      .child("Pick a context from your kubeconfig: vigie finds Argo CD, Prometheus and Loki in it by itself. Or ask your agent: `vigie add <name>`."))
    .when(Boolean(tab.error), (e) => e.child(errorBox(view, t, `vigie-add-err-${tab.id}`, tab.error)))
    .when(!list && !tab.error, (e) => e.child(dimText(t, "Reading your kubeconfig…")))
    .when(Boolean(list), (e) => e.child(section(t, `Contexts · ${list.length}`, list.map((c, i) => line(`vigie-add-${tab.id}-${i}`, t, [
      div().w(8).h(8).rounded(4).flex_none().bg(stageColor(t, c.stage)),
      div().w(260).flex_none().truncate().font_semibold().child(c.name),
      div().w(60).flex_none().text_size(11).text_color(stageColor(t, c.stage)).child(c.stage),
      div().flex_1().min_w(0).truncate().text_size(11).text_color(t.dim).child(c.server ?? ""),
      c.added ? div().text_size(11.5).text_color(t.ansi2).child(`added as ${c.added}`)
        : tab.adding === c.name ? div().text_size(11.5).text_color(t.dim).child("adding…")
          : view.button(`vigie-add-btn-${tab.id}-${i}`, `Add as ${shortName(c.name)}`, (cx) => view.addCluster(tab, c, cx), { t, primary: c.current }),
    ])))))
    .when(Boolean(tab.notes?.length), (e) => e.child(section(t, "What discovery found", tab.notes.map((n) => dimText(t, n)))));
}

export function helpBody(view, t) {
  const keys = [
    ["↑ ↓ ← → Enter", "move in the tree, open"], ["/", "filter apps, namespaces, workloads"], ["Ctrl+Shift+] / [", "next / previous tab"],
    ["Cmd/Ctrl+W", "close the tab"], ["Shift+Enter", "the selected row's menu"], ["?", "this help"],
  ];
  return v_flex().id("vigie-help").size_full().overflow_y_scroll().p(16).gap(6).text_size(12.5)
    .child(div().font_semibold().pb(6).child("Keys"))
    .children(keys.map(([k, what], i) => h_flex().id(`vigie-key-${i}`).gap(12).child(div().w(170).flex_none().text_color(t.accent).child(k)).child(div().text_color(t.muted).child(what))))
    .child(div().pt(14).text_color(t.muted).child("Your agents use the same clusters from the terminal: `vigie --skill` tells them how."));
}

// ── Grafana dashboards ───────────────────────────────────────────────────

const SCOPES = [["workload", "About a workload"], ["pod", "About a pod"], ["namespace", "About a namespace"], ["cluster", "The cluster"]];

export function dashboardsBody(view, tab, t) {
  const d = view.state(tab.cluster).dashboards;
  if (!d?.list) return d?.error ? errorBox(view, t, `vigie-dl-err-${tab.id}`, d.error) : dimText(t, "Looking for dashboards…");
  const f = (tab.filter ?? "").toLowerCase();
  const list = d.list.filter((x) => !f || x.title.toLowerCase().includes(f));
  return v_flex().id(`vigie-dl-${tab.id}`).size_full().overflow_y_scroll().pb(16)
    .child(toolbar(t, [div().font_semibold().child("Grafana dashboards"), div().text_size(11.5).text_color(t.dim).child(`${d.list.length} in ${tab.cluster}, read from the cluster`)],
      [view.button(`vigie-dl-reload-${tab.id}`, "↻", (cx) => view.loadDashboards(tab.cluster, cx, true), { t })]))
    .when(!d.list.length, (e) => e.child(dimText(t, "None found: vigie reads ConfigMaps labelled grafana_dashboard (kube-prometheus-stack, Grafana's sidecar) and grafana-operator's GrafanaDashboards.")))
    .children(SCOPES.map(([scope, label]) => [scope, label, list.filter((x) => x.scope === scope)]).filter(([, , xs]) => xs.length).map(([scope, label, xs]) =>
      section(t, `${label} · ${xs.length}`, xs.map((x, i) => line(`vigie-dl-${tab.id}-${scope}-${i}`, t, [
        div().w(380).flex_none().truncate().font_semibold().child(x.title),
        div().w(70).flex_none().text_size(11).text_color(t.dim).child(`${x.panels} panels`),
        div().flex_1().min_w(0).truncate().text_size(11).text_color(t.dim).child(x.vars.map((v) => `$${v}`).join(" ")),
      ], (cx) => view.openDashboard(tab.cluster, x, null, cx))))));
}

const PANEL_ROW = 236;

function panelCard(id, meta, p, t, width) {
  const title = meta.title || "untitled";
  const card = v_flex().id(id).w(width).flex_none().h(PANEL_ROW - 12).p(10).gap(6).rounded(8).border_1().border_color(t.border).overflow_hidden();
  if (!p) return card.child(div().text_size(12).font_semibold().truncate().child(title)).child(div().text_size(11).text_color(t.dim).child("loading…"));
  const format = grafanaUnit(p.unit, p.title);
  if (p.error) return card.child(div().text_size(12).font_semibold().truncate().child(title)).child(div().text_size(11).text_color(t.ansi1).child(p.error));
  if (["stat", "gauge", "bargauge", "singlestat"].includes(p.kind) && p.series.length) {
    const palette = [t.accent, t.ansi2, t.ansi5, t.ansi3, t.ansi6, t.ansi4];
    return card.child(div().text_size(12).font_semibold().truncate().child(title))
      .child(h_flex().gap(16).flex_wrap().children(p.series.slice(0, 4).map((s, i) => v_flex().min_w(0)
        .child(div().text_size(22).font_semibold().text_color(palette[i % palette.length]).child(format(s.points.at(-1)?.[1])))
        .child(div().text_size(10.5).text_color(t.dim).truncate().child(s.name)))));
  }
  return card.child(lineChart(`${id}-c`, p.series, { t, title, format, height: 110, bare: true, more: p.more }));
}

/** A dashboard: its layout at once, each panel's data as it comes into view. */
export function dashboardBody(view, tab, t) {
  const ctx = tab.ctx;
  const about = ctx ? `${ctx.kind ? `${ctx.kind} ${ctx.name} · ` : ""}${ctx.namespace ?? ""}` : "every namespace";
  const panels = tab.layout ?? [];
  const rows = [];
  for (let i = 0; i < panels.length; i += 2) rows.push(panels.slice(i, i + 2));
  // Cards are drawn with paths, so a whole dashboard is cheap to draw; its panels load top first.
  const width = Math.max(320, tab.width ?? 900), card = Math.floor((width - 24 - 10 - 12) / 2);
  tab.wanted = panels.map((m) => m.index);
  const list = v_flex().id(`vigie-db-${tab.id}`).size_full().overflow_y_scroll().gap(10).pb(12)
    .children(rows.map((pair, r) => h_flex().id(`vigie-db-row-${tab.id}-${r}`).px(12).gap(10).items_start()
      .children(pair.map((m) => panelCard(`vigie-db-${tab.id}-${m.index}`, m, tab.data?.[m.index], t, card)))));
  return v_flex().size_full().min_h(0)
    .child(toolbar(t, [div().font_semibold().truncate().child(tab.title), div().text_size(11.5).text_color(t.dim).child(about)], [
      div().text_size(11).text_color(t.dim).child(panels.length ? `${Object.keys(tab.data ?? {}).length}/${panels.length} panels` : ""),
      seg(`vigie-db-range-${tab.id}`, t, RANGES, tab.range, (r, cx) => { tab.range = r; view.loadDashboard(tab, cx); }),
      view.button(`vigie-db-reload-${tab.id}`, "↻", (cx) => view.loadDashboard(tab, cx), { t }),
    ]))
    .when(Boolean(tab.error), (e) => e.child(errorBox(view, t, `vigie-db-err-${tab.id}`, tab.error)))
    .when(!tab.layout && !tab.error, (e) => e.child(dimText(t, "Reading the dashboard…")))
    .when(rows.length > 0, (e) => e.child(div().id(`vigie-db-area-${tab.id}`).flex_1().min_h(0).pt(12).relative()
      .on_size_change((size, cx) => { if (Math.abs((tab.width ?? 0) - size.width) > 2) { tab.width = size.width; cx.notify(); } })
      .child(list).child(Scrollbar.vertical(`vigie-db-${tab.id}`).absolute().inset_0())));
}
