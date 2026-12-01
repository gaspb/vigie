// Your clusters in herdr, on `vigie serve`: clusters → this repo's apps, Argo CD apps, namespaces →
// workloads on the left; what needs a look, apps, workloads, logs and metrics on the right.
// Open it as a tab: tab.new {mod: "vigie", name: "Clusters"}.
import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex, InputState, TextareaState, Input, Scrollbar, ScrollHandle, VirtualListScrollHandle, v_virtual_list, h_resizable, resizable_panel } from "gpui-base";
import { spaces, focused, theme, settings, props, nextCommand, run, exec } from "herdr";
import { call, missing, INSTALL } from "./api.js";
import { openMenu, menuLayer, menuKey } from "./menu.js";
import { openAsk, closeAsk, sendAsk, nextTarget, shortKind, draft, clearDraft } from "./ask.js";
import { logsBody, visibleEntries } from "./logs.js";
import { checkAlerts, statusBody, alertsBody, statusInLayout } from "./alerts.js";
import { prefs, toggleIn, setSection, toggleView, forget } from "./prefs.js";
import { loadDeploys, deployBody, shortState, worst, stateColor } from "./deploys.js";
import { overviewBody, appBody, workloadBody, queryBody, objectBody, alertBody, addBody, helpBody, dashboardsBody, dashboardBody, healthColor, stageColor, copyable, shortName } from "./views.js";

const TREE_ROW = 26;
// Views that open in place of the one shown (a breadcrumb leads back); the others get a tab.
const BROWSE = ["overview", "app", "workload", "logs", "object", "dashboards", "dashboard", "alert", "deploy"];
const SEP = "\u0001";
const enc = encodeURIComponent;

export default class Vigie extends View {
  init(_props, cx) {
    this.statusMode = Boolean(props()?.status);
    this.handle = cx.focus_handle();
    this.treeHandle = cx.focus_handle();
    this.menuHandle = cx.focus_handle();
    this.treeScroll = VirtualListScrollHandle.new();
    this.spaceId = props()?.space ?? spaces().find((s) => s.active)?.id;
    this.cwd = props()?.folder ?? null;
    this.clusters = null; this.error = null; this.repo = null;
    this.states = {};
    this.tabs = []; this.active = null; this.seq = 0;
    this.treeSel = null; this.ctx = null; this.origin = null; this.filter = "";
    this.filterInput = InputState.new({ placeholder: "Filter apps, namespaces, workloads…" });
    this.filterInput.on("change", (_e, cx) => { this.filter = this.filterInput.value().toLowerCase(); this.loadFiltered(cx); cx.notify(); });
    this.askInput = TextareaState.new({ placeholder: "Your question (what's below goes along)", rows: 2 });
    this.askInput.set_auto_grow(2, 8);
    this.askInput.on("submit", (_e, cx) => { const t = this.activeTab(); if (t?.ask) sendAsk(this, t, cx); });
    this.confirmInput = InputState.new({ placeholder: "Type the cluster's name" });
    this.confirmInput.on("submit", (_e, cx) => { const t = this.activeTab(); if (t?.confirming) this.runConfirmed(t, this.confirmInput.value().trim(), cx); });
    try {
      cx.bind_keys([
        { keystroke: "escape", action: "vigie_ask_cancel", context: "VigieAsk > Input" },
        { keystroke: "tab", action: "vigie_ask_next", context: "VigieAsk > Input" },
        { keystroke: "escape", action: "vigie_confirm_cancel", context: "VigieConfirm > Input" },
        { keystroke: "escape", action: "vigie_filter_clear", context: "VigieFilter > Input" },
        { keystroke: "down", action: "vigie_filter_down", context: "VigieFilter > Input" },
      ]);
    } catch (e) { this.keysError = String(e); }
    cx.timer.after(3000, (cx) => checkAlerts(this, cx));
    cx.timer.every(60000, (cx) => checkAlerts(this, cx));
    // In the status bar: only the alerts, compact.
    if (this.statusMode) return;
    this.wanted = props()?.open ?? null;
    if (props()?.tab === "alerts") this.openAlerts(cx);
    cx.spawn(async (cx) => { try { this.statusInLayout = await statusInLayout(); } catch {} cx.notify(); });
    this.load(cx);
    cx.timer.every(15000, (cx) => this.load(cx, true));
    cx.timer.after(2000, (cx) => loadDeploys(this, cx));
    cx.timer.every(15000, (cx) => loadDeploys(this, cx));
    cx.timer.every(10000, (cx) => this.refreshActive(cx));
    cx.timer.every(4000, (cx) => { const t = this.activeTab(); if (t?.kind === "logs" && t.follow && !t.loading) this.loadLogs(t, cx, true); });
    cx.timer.every(250, (cx) => this.pumpDashboard(cx));
    cx.spawn(async (cx) => {
      for (;;) {
        const command = await nextCommand();
        if (command === "focus") this.handle.focus();
        if (command === "refresh") this.load(cx);
        cx.notify();
      }
    });
  }

  folder() {
    if (this.cwd) return this.cwd;
    const s = spaces().find((x) => x.id === this.spaceId);
    const found = s?.folder || focused()?.cwd || null;
    if (found) this.cwd = found;
    return found;
  }

  /** A request about a cluster; `cwd` lets the engine tell which apps are this repo's. */
  api(method, path, body) {
    const sep = path.includes("?") ? "&" : "?";
    return call(method, `${path}${sep}cwd=${enc(this.folder() ?? "")}`, body);
  }

  cluster(name) {
    return this.clusters?.find((c) => c.name === name);
  }

  state(name) {
    return (this.states[name] ??= { open: false, overview: null, loading: false, error: null, nsOpen: new Set(), workloads: {} });
  }

  // ── data ──────────────────────────────────────────────────────────────

  load(cx, quiet = false) {
    // One at a time; a call during a load runs once it's done (an add would miss its discovery otherwise).
    if (this.loading) { this.reloadAfter = true; return; }
    this.loading = true;
    this.reloadAfter = false;
    cx.spawn(async (cx) => {
      try {
        const out = await this.api("GET", "/clusters");
        const first = this.clusters === null;
        this.clusters = out.clusters; this.repo = out.repo; this.file = out.file; this.update = out.update; this.error = null;
        if (first) this.firstOpen(cx);
        for (const c of this.clusters) if (this.state(c.name).open && !c.discovering) this.loadOverview(c.name, cx, true);
        const add = this.tabs.find((x) => x.kind === "add" && x.watching);
        const watched = add && this.cluster(add.watching);
        if (watched && !watched.discovering) { add.notes = watched.discovery_error ? [watched.discovery_error] : watched.notes ?? []; add.watching = null; }
        if (this.clusters.some((c) => c.discovering)) cx.timer.after(3000, (cx) => this.load(cx, true));
      } catch (e) {
        if (!quiet || !this.clusters) this.error = missing(e) ? `vigie is not installed. ${INSTALL}` : String(e.message ?? e);
      } finally {
        this.loading = false;
        cx.notify();
        if (this.reloadAfter) this.load(cx, true);
      }
    });
  }

  /** The first time: the only cluster (or the default one) opens; with none, adding one does. */
  firstOpen(cx) {
    if (this.wanted && this.cluster(this.wanted.cluster)) { this.openTarget(this.wanted, cx); this.wanted = null; return; }
    if (this.tabs.some((x) => x.kind === "alerts")) return;
    if (!this.clusters.length) { this.openAdd(cx); return; }
    const pick = this.clusters.length === 1 ? this.clusters[0] : null;
    if (pick) { this.toggleCluster(pick.name, cx); this.openOverview(pick.name, cx); }
  }

  loadOverview(name, cx, quiet = false) {
    const s = this.state(name);
    if (s.loading) return;
    s.loading = true;
    if (!quiet) s.error = null;
    cx.spawn(async (cx) => {
      try { s.overview = await this.api("GET", `/clusters/${enc(name)}/overview`); s.error = null; }
      catch (e) { if (!quiet || !s.overview) s.error = String(e.message ?? e); }
      finally { s.loading = false; cx.notify(); }
    });
    cx.notify();
  }

  loadNamespace(name, ns, cx) {
    const s = this.state(name), w = (s.workloads[ns] ??= { list: null, loading: false, error: null });
    if (w.loading) return;
    w.loading = true;
    cx.spawn(async (cx) => {
      try { w.list = (await this.api("GET", `/clusters/${enc(name)}/workloads?ns=${enc(ns)}`)).workloads; w.error = null; }
      catch (e) { w.error = String(e.message ?? e); }
      finally { w.loading = false; cx.notify(); }
    });
  }

  /** While filtering, open clusters' namespaces load so their workloads can match. */
  loadFiltered(cx) {
    if (!this.filter) return;
    for (const c of this.clusters ?? []) {
      const s = this.state(c.name);
      if (!s.open || !s.overview) continue;
      for (const ns of s.overview.namespaces ?? []) if (!s.workloads[ns.name]) this.loadNamespace(c.name, ns.name, cx);
    }
  }

  toggleCluster(name, cx) {
    const s = this.state(name);
    s.open = !s.open;
    if (s.open && !s.overview) this.loadOverview(name, cx);
    cx.notify();
  }

  rediscover(name, cx) {
    this.flash(`Looking at ${name} again…`, cx);
    cx.spawn(async (cx) => {
      try {
        const out = await call("POST", `/clusters/${enc(name)}/discover`);
        const c = out.cluster;
        this.flash(`${name}: ${[c.argocd ? "Argo CD" : null, c.metrics ? c.metrics.split(" · ")[0] : null, c.logs ? c.logs.split(" · ")[0] : null].filter(Boolean).join(", ") || "nothing found"}`, cx);
        this.load(cx, true);
      } catch (e) { this.flash(String(e.message ?? e), cx); }
    });
  }

  removeCluster(name, cx) {
    cx.spawn(async (cx) => {
      try {
        await call("DELETE", `/clusters/${enc(name)}`);
        delete this.states[name];
        forget(name);
        for (const t of this.tabs.filter((x) => x.cluster === name)) this.closeTab(t.id, cx);
        this.flash(`Removed ${name} (its kubeconfig context stays)`, cx);
        this.load(cx);
      } catch (e) { this.flash(String(e.message ?? e), cx); }
    });
  }

  // ── tabs ──────────────────────────────────────────────────────────────

  addTab(tab, cx) {
    tab.id = `t${++this.seq}`;
    this.tabs.push(tab);
    this.active = tab.id;
    cx.notify();
    return tab;
  }

  /**
   * Opens a view in place of the one shown (which goes into its trail, for the breadcrumb), or
   * in a tab of its own on Ctrl/Cmd/Shift+click, or when the tab shown isn't for browsing.
   * Null when it's already what's shown, or another tab has it and a new tab was asked for.
   */
  show(spec, same, cx) {
    const cur = this.activeTab(), fresh = this.newTabWanted();
    if (cur && same(cur)) return null;
    if (fresh || !cur || !BROWSE.includes(cur.kind)) return this.existing(same, cx) ? null : this.addTab(spec, cx);
    // A new object in the same tab: answers still on their way for the old view land in the old one.
    const next = { ...spec, id: cur.id, trail: [...(cur.trail ?? []), this.snapshot(cur)].slice(-12) };
    this.tabs[this.tabs.indexOf(cur)] = next;
    cx.notify();
    return next;
  }

  snapshot(tab) {
    const { trail, ask, confirming, ...rest } = tab;
    return rest;
  }

  /** Back to the trail's `index`-th view. */
  back(tab, index, cx) {
    const target = tab.trail?.[index];
    if (!target) return;
    tab = Object.assign({}, target, { id: tab.id, trail: tab.trail.slice(0, index) });
    this.tabs[this.tabs.findIndex((x) => x.id === tab.id)] = tab;
    if (tab.kind === "app") this.loadApp(tab, cx, true);
    else if (tab.kind === "workload") this.loadWorkload(tab, cx);
    else if (tab.kind === "logs") this.loadLogs(tab, cx, true);
    else if (tab.kind === "overview") this.loadOverview(tab.cluster, cx, true);
    cx.notify();
  }

  /** What reopens a tab's view (for pins), or null for views that can't be pinned. */
  viewSpec(tab) {
    const pick = (keys) => Object.fromEntries(keys.filter((k) => tab[k] !== undefined && tab[k] !== null).map((k) => [k, tab[k]]));
    const base = { kind: tab.kind, cluster: tab.cluster, title: tab.title };
    switch (tab.kind) {
      case "overview": case "dashboards": case "deploy": return base;
      case "app": return { ...base, ...pick(["ns", "name"]) };
      case "workload": return { ...base, ...pick(["wkind", "ns", "name", "range"]) };
      case "logs": return { ...base, ...pick(["wkind", "ns", "name", "pod", "source", "since"]), grep: tab.grepInput?.value() || undefined };
      case "object": return { ...base, ...pick(["okind", "ns", "name", "group"]) };
      case "dashboard": return { ...base, ...pick(["dash", "ctx", "range"]) };
      case "alert": return { ...base, ...pick(["ns", "alertname"]) };
      case "query": {
        const query = tab.inputState?.value() ?? "";
        return { ...base, ...pick(["lang", "range"]), query, title: query ? (query.length > 40 ? `${query.slice(0, 40)}…` : query) : tab.title };
      }
      default: return null;
    }
  }

  viewKey(spec) {
    const { title, ...rest } = spec;
    return JSON.stringify(rest);
  }

  isPinned(tab) {
    const spec = this.viewSpec(tab);
    return Boolean(spec?.cluster) && prefs(spec.cluster).views.some((v) => v.key === this.viewKey(spec));
  }

  togglePin(tab, cx) {
    const spec = this.viewSpec(tab);
    if (!spec?.cluster) return;
    const pinned = this.isPinned(tab);
    toggleView(spec.cluster, { key: this.viewKey(spec), title: spec.title, spec });
    this.flash(pinned ? `Unpinned ${spec.title}` : `Pinned ${spec.title} to the sidebar`, cx);
  }

  /** Reopens a pinned view as it was. */
  openView(spec, cx) {
    const c = spec.cluster;
    if (!this.state(c).open) this.toggleCluster(c, cx);
    switch (spec.kind) {
      case "overview": this.openOverview(c, cx); break;
      case "dashboards": this.openDashboards(c, cx); break;
      case "app": this.openApp(c, spec.ns, spec.name, cx); break;
      case "workload": this.openWorkload(c, spec.wkind, spec.ns, spec.name, cx); break;
      case "object": this.openObject(c, spec.group ?? "", spec.okind, spec.ns, spec.name, cx); break;
      case "dashboard": this.openDashboard(c, { id: spec.dash, title: spec.title }, spec.ctx ?? null, cx); break;
      case "query": this.openQuery(c, spec.lang, cx, spec.query); break;
      case "alert": this.openAlert({ cluster: c, ns: spec.ns, alertname: spec.alertname }, cx); break;
      case "deploy": this.openDeploy(c, cx); break;
      case "logs": {
        this.openLogs(c, spec.wkind, spec.ns, spec.name, spec.pod ?? null, cx);
        const tab = this.activeTab();
        if (tab?.kind === "logs") {
          Object.assign(tab, { source: spec.source ?? "pods", since: spec.since ?? "15m" });
          if (spec.grep) tab.grepInput.set_value(spec.grep);
          this.loadLogs(tab, cx);
        }
        break;
      }
    }
  }

  /** Whether the press that led here held Ctrl, Cmd or Shift (read once). */
  newTabWanted() {
    const m = this.mods;
    this.mods = null;
    return Boolean(m && (m.platform || m.control || m.shift));
  }

  breadcrumb(tab, t) {
    const pinned = this.isPinned(tab);
    const pin = div().id(`vigie-pin-${tab.id}`).flex_none().px(6).rounded(4).cursor_pointer().text_color(pinned ? t.accent : t.dim)
      .hover((s) => s.bg(t.hover).text_color(t.foreground)).tooltip(pinned ? "Unpin from the sidebar" : "Pin to the sidebar")
      .on_click((_e, cx) => this.togglePin(tab, cx)).child(pinned ? "Pinned ✓" : "Pin");
    const link = (i, label) => div().id(`vigie-crumb-${tab.id}-${i}`).px(4).rounded(4).truncate().cursor_pointer().text_color(t.muted)
      .hover((s) => s.bg(t.hover).text_color(t.foreground)).on_click((_e, cx) => this.back(tab, i, cx)).child(label);
    return h_flex().h(28).flex_none().px(10).gap(4).items_center().border_b(1).border_color(t.border).text_size(11.5).overflow_x_scroll()
      .children((tab.trail ?? []).flatMap((x, i) => [link(i, x.title), div().text_color(t.dim).child("›")]))
      .child(div().px(4).text_color(t.foreground).truncate().child(tab.title))
      .child(div().flex_1())
      .when(Boolean(tab.trail?.length), (e) => e.child(div().text_size(10.5).text_color(t.dim).flex_none().child("Esc back")))
      .child(pin);
  }

  /** The tab matching `same`, brought forward; or null. */
  existing(same, cx) {
    const t = this.tabs.find(same);
    if (t) { this.active = t.id; cx.notify(); }
    return t ?? null;
  }

  closeTab(id, cx) {
    const i = this.tabs.findIndex((x) => x.id === id);
    if (i < 0) return;
    const [tab] = this.tabs.splice(i, 1);
    for (const x of [tab, ...(tab.trail ?? [])]) for (const r of [x.grepInput, x.inputState, x.scroll, x.wrapScroll]) r?.release?.();
    if (this.active === id) this.active = this.tabs[Math.min(i, this.tabs.length - 1)]?.id ?? null;
    cx.notify();
  }

  activeTab() {
    return this.tabs.find((x) => x.id === this.active);
  }

  cycleTab(delta, cx) {
    if (!this.tabs.length) return;
    const i = this.tabs.findIndex((x) => x.id === this.active);
    this.active = this.tabs[(i + delta + this.tabs.length) % this.tabs.length].id;
    cx.notify();
  }

  refreshActive(cx) {
    const t = this.activeTab();
    if (!t) return;
    if (t.kind === "app" && !t.loading) this.loadApp(t, cx, true);
    if (t.kind === "workload" && !t.loading) this.loadWorkload(t, cx);
    if (t.kind === "deploy") loadDeploys(this, cx, true);
  }

  openOverview(name, cx) {
    if (!this.show({ kind: "overview", cluster: name, title: name }, (x) => x.kind === "overview" && x.cluster === name, cx)) return;
    if (!this.state(name).overview) this.loadOverview(name, cx);
  }

  openApp(cluster, ns, name, cx) {
    const tab = this.show({ kind: "app", cluster, ns, name, title: name, detail: null, metrics: {} }, (x) => x.kind === "app" && x.cluster === cluster && x.ns === ns && x.name === name, cx);
    if (!tab) return;
    this.loadApp(tab, cx);
  }

  loadApp(tab, cx, quiet = false) {
    tab.loading = true;
    cx.spawn(async (cx) => {
      try {
        const first = !tab.detail;
        tab.detail = await this.api("GET", `/clusters/${enc(tab.cluster)}/apps/${enc(tab.ns)}/${enc(tab.name)}`);
        tab.error = null;
        const a = tab.detail.app;
        if (first && (a.health !== "Healthy" || a.sync !== "Synced" || a.operation?.phase === "Failed")) this.loadWhy(tab, cx);
        if (first || Date.now() - (tab.metricsAt ?? 0) > 30000) this.loadAppMetrics(tab, cx);
      } catch (e) { if (!quiet || !tab.detail) tab.error = String(e.message ?? e); }
      finally { tab.loading = false; cx.notify(); }
    });
  }

  loadAppMetrics(tab, cx) {
    if (!this.cluster(tab.cluster)?.metrics) return;
    tab.metricsAt = Date.now();
    const kinds = ["Deployment", "StatefulSet", "DaemonSet"];
    for (const r of tab.detail.resources.filter((x) => kinds.includes(x.kind)).slice(0, 3)) {
      const ns = r.namespace ?? tab.detail.app.destination;
      cx.spawn(async (cx) => {
        try { tab.metrics[`${r.kind}/${r.namespace}/${r.name}`] = await call("GET", `/clusters/${enc(tab.cluster)}/workloads/${r.kind}/${enc(ns)}/${enc(r.name)}/metrics?range=1h`); }
        catch (e) { tab.metrics[`${r.kind}/${r.namespace}/${r.name}`] = { error: String(e.message ?? e) }; }
        cx.notify();
      });
    }
  }

  openWorkload(cluster, kind, ns, name, cx) {
    const tab = this.show({ kind: "workload", cluster, wkind: kind, ns, name, title: name, detail: null, metrics: null, charts: [], range: "1h" },
      (x) => x.kind === "workload" && x.cluster === cluster && x.wkind === kind && x.ns === ns && x.name === name, cx);
    if (!tab) return;
    this.loadWorkload(tab, cx, true);
    this.loadDashboards(cluster, cx);
  }

  loadWorkload(tab, cx, withMetrics = false) {
    tab.loading = true;
    cx.spawn(async (cx) => {
      try {
        const first = !tab.detail;
        tab.detail = await call("GET", `/clusters/${enc(tab.cluster)}/workloads/${tab.wkind}/${enc(tab.ns)}/${enc(tab.name)}`);
        tab.error = null;
        if (first && (tab.detail.workload.problems.length || tab.detail.pods.some((p) => p.problem))) this.loadWhy(tab, cx);
      } catch (e) { if (!tab.detail) tab.error = String(e.message ?? e); }
      finally { tab.loading = false; cx.notify(); }
    });
    if (withMetrics || Date.now() - (tab.metricsAt ?? 0) > 30000) this.loadMetrics(tab, cx);
  }

  loadMetrics(tab, cx) {
    if (!this.cluster(tab.cluster)?.metrics) return;
    tab.metricsAt = Date.now();
    cx.spawn(async (cx) => {
      try { tab.metrics = await call("GET", `/clusters/${enc(tab.cluster)}/workloads/${tab.wkind}/${enc(tab.ns)}/${enc(tab.name)}/metrics?range=${tab.range}`); }
      catch (e) { tab.metrics = { error: String(e.message ?? e) }; }
      for (const ch of tab.charts) this.loadChart(tab, ch, cx);
      cx.notify();
    });
  }

  /** A metric of the workload's own, charted under its usage (or taken away). */
  toggleChart(tab, metric, cx) {
    const i = tab.charts.findIndex((x) => x.name === metric.name);
    if (i >= 0) { tab.charts.splice(i, 1); cx.notify(); return; }
    const ch = { name: metric.name, query: metric.query, series: null, error: null };
    tab.charts.push(ch);
    this.loadChart(tab, ch, cx);
    cx.notify();
  }

  loadChart(tab, ch, cx) {
    cx.spawn(async (cx) => {
      try { ch.series = (await call("POST", `/clusters/${enc(tab.cluster)}/promql`, { query: ch.query, range: tab.range })).series; ch.error = null; }
      catch (e) { ch.error = String(e.message ?? e); }
      cx.notify();
    });
  }

  /** A pod from the overview: its workload when it has one, else its logs. */
  openPod(cluster, p, cx) {
    const [kind, owner] = (p.owner ?? "").split("/");
    if (kind === "ReplicaSet") this.openWorkload(cluster, "Deployment", p.namespace, owner.replace(/-[a-z0-9]+$/, ""), cx);
    else if (kind === "StatefulSet" || kind === "DaemonSet") this.openWorkload(cluster, kind, p.namespace, owner, cx);
    else if (kind === "Job" && /-\d+$/.test(owner)) this.openWorkload(cluster, "CronJob", p.namespace, owner.replace(/-\d+$/, ""), cx);
    else this.openLogs(cluster, "Pod", p.namespace, p.name, p.name, cx);
  }

  openLogs(cluster, kind, ns, name, pod, cx) {
    const same = (x) => x.kind === "logs" && x.cluster === cluster && x.wkind === kind && x.ns === ns && x.name === name && (x.pod ?? null) === (pod ?? null);
    const tab = this.show({ kind: "logs", cluster, wkind: kind, ns, name, pod, title: `logs · ${pod ?? name}`, source: "pods", since: "15m", follow: true, lines: null }, same, cx);
    if (!tab) return;
    tab.scroll = VirtualListScrollHandle.new();
    tab.wrapScroll = ScrollHandle.new();
    tab.wrap = false;
    tab.grepInput = InputState.new({ placeholder: "Only lines with…" });
    tab.grepInput.on("submit", (_e, cx) => this.loadLogs(tab, cx));
    this.loadLogs(tab, cx);
  }

  loadLogs(tab, cx, quiet = false) {
    tab.loading = true;
    const grep = tab.grepInput?.value() ?? "";
    if (tab.source !== "backend" && tab.since === "7d") tab.since = "24h";
    // A filter searches further back: the pods' logs are read in full for it.
    const tail = grep ? 10000 : 1000;
    const q = `since=${tab.since}&tail=${tail}&grep=${enc(grep)}${tab.source === "backend" ? "&source=backend" : ""}${tab.pod && tab.wkind !== "Pod" ? `&pod=${enc(tab.pod)}` : ""}`;
    const path = tab.wkind === "Pod"
      ? `/clusters/${enc(tab.cluster)}/pods/${enc(tab.ns)}/${enc(tab.name)}/logs?${q}`
      : `/clusters/${enc(tab.cluster)}/workloads/${tab.wkind}/${enc(tab.ns)}/${enc(tab.name)}/logs?${q}`;
    cx.spawn(async (cx) => {
      try {
        const out = await call("GET", path);
        const atEnd = !tab.lines || (tab.follow && !tab.picked?.size);
        tab.lines = out.lines; tab.query = out.query ?? null; tab.older = Boolean(out.older); tab.error = null; tab.loadedAt = Date.now();
        if (atEnd && tab.lines.length) this.followEnd(tab);
      } catch (e) { if (!quiet || !tab.lines) tab.error = String(e.message ?? e); }
      finally { tab.loading = false; cx.notify(); }
    });
    cx.notify();
  }

  /** History before the oldest line shown (the log backend): prepended; following stops so it stays. */
  loadOlder(tab, cx) {
    if (tab.loadingOlder || !tab.lines?.length) return;
    tab.loadingOlder = true;
    tab.follow = false;
    const grep = tab.grepInput?.value() ?? "";
    const before = tab.lines[0].ts;
    cx.spawn(async (cx) => {
      try {
        const out = await call("GET", `/clusters/${enc(tab.cluster)}/workloads/${tab.wkind}/${enc(tab.ns)}/${enc(tab.name)}/logs?source=backend&since=${tab.since}&tail=1000&grep=${enc(grep)}&before=${enc(before)}`);
        const shown = visibleEntries(tab).length;
        tab.lines = [...out.lines, ...tab.lines];
        tab.older = Boolean(out.older) && out.lines.length > 0;
        tab.wrapScroll.scroll_to_item(visibleEntries(tab).length - shown);
      } catch (e) { this.flash(String(e.message ?? e), cx); }
      finally { tab.loadingOlder = false; cx.notify(); }
    });
    cx.notify();
  }

  /** Shows the last line, in whichever list the logs are in. */
  followEnd(tab) {
    const n = visibleEntries(tab).length;
    if (!n) return;
    tab.wrapScroll.scroll_to_item(Math.min(n, 1000) - 1);
  }

  openQuery(cluster, lang, cx, query) {
    const tab = this.addTab({ kind: "query", cluster, lang, title: lang === "promql" ? `metrics · ${cluster}` : `logs · ${cluster}`, range: "1h", result: null }, cx);
    tab.inputState = InputState.new({ placeholder: lang === "promql" ? "PromQL, like rate(http_requests_total[5m])" : "LogQL, like {namespace=\"api\"} |= \"error\"" });
    tab.inputState.on("submit", (_e, cx) => this.runQuery(tab, cx));
    if (query) { tab.inputState.set_value(query); this.runQuery(tab, cx); }
    tab.inputState.focus();
  }

  runQuery(tab, cx) {
    const query = tab.inputState.value().trim();
    if (!query || tab.running) return;
    tab.running = true;
    cx.spawn(async (cx) => {
      try {
        const out = await call("POST", `/clusters/${enc(tab.cluster)}/${tab.lang}`, { query, range: tab.range, limit: 500 });
        tab.result = tab.lang === "promql" ? { series: out.series, query } : { lines: out.lines.slice().reverse(), query };
      } catch (e) { tab.result = { error: String(e.message ?? e) }; }
      finally { tab.running = false; cx.notify(); }
    });
    cx.notify();
  }

  openObject(cluster, group, kind, ns, name, cx) {
    const tab = this.show({ kind: "object", cluster, okind: kind, ns, name, title: `${kind}/${name}`, object: null },
      (x) => x.kind === "object" && x.cluster === cluster && x.okind === kind && x.ns === ns && x.name === name, cx);
    if (!tab) return;
    cx.spawn(async (cx) => {
      try { tab.object = await call("GET", `/clusters/${enc(cluster)}/object?group=${enc(group)}&kind=${enc(kind)}&name=${enc(name)}${ns ? `&ns=${enc(ns)}` : ""}`); }
      catch (e) { tab.error = String(e.message ?? e); }
      cx.notify();
    });
  }

  /** The cluster's Grafana dashboards, read once per panel (↻ reads them again). */
  loadDashboards(cluster, cx, again = false) {
    const s = this.state(cluster);
    const c = this.cluster(cluster);
    if (!(c?.metrics || c?.grafana) || (s.dashboards && !again) || s.dashboards?.loading) return;
    s.dashboards = { list: s.dashboards?.list ?? null, loading: true, error: null };
    cx.spawn(async (cx) => {
      try { s.dashboards = { list: (await call("GET", `/clusters/${enc(cluster)}/dashboards`)).dashboards, loading: false, error: null }; }
      catch (e) { s.dashboards = { list: null, loading: false, error: String(e.message ?? e) }; }
      cx.notify();
    });
  }

  openDashboards(cluster, cx) {
    if (!this.show({ kind: "dashboards", cluster, title: `dashboards · ${cluster}` }, (x) => x.kind === "dashboards" && x.cluster === cluster, cx)) return;
    this.loadDashboards(cluster, cx);
  }

  /** A dashboard with its variables filled for `ctx` ({namespace, kind, name}), or for everything. */
  openDashboard(cluster, d, ctx, cx) {
    const same = (x) => x.kind === "dashboard" && x.cluster === cluster && x.dash === d.id && JSON.stringify(x.ctx) === JSON.stringify(ctx);
    const short = d.title.split(" / ").pop();
    const tab = this.show({ kind: "dashboard", cluster, dash: d.id, ctx, title: ctx?.name ? `${short} · ${ctx.name}` : short, range: "1h", data: null }, same, cx);
    if (!tab) return;
    this.loadDashboard(tab, cx);
  }

  /** The dashboard's layout; its panels then load as they come into view (pumpDashboard). */
  loadDashboard(tab, cx) {
    tab.data = {};
    tab.inflight = new Set();
    tab.gen = (tab.gen ?? 0) + 1;
    tab.scroll ??= VirtualListScrollHandle.new();
    if (tab.layout) { cx.notify(); return; }
    cx.spawn(async (cx) => {
      try {
        tab.layout = (await call("POST", `/clusters/${enc(tab.cluster)}/dashboards/render`, { id: tab.dash, layout: true })).panels;
        tab.error = null;
      } catch (e) { tab.error = String(e.message ?? e); }
      cx.notify();
    });
    cx.notify();
  }

  /** Fetches the panels on screen that aren't loaded, four at a time. */
  pumpDashboard(cx) {
    const tab = this.activeTab();
    if (tab?.kind !== "dashboard" || !tab.layout || !tab.wanted) return;
    const gen = tab.gen;
    const missing = tab.wanted.filter((i) => !(i in tab.data) && !tab.inflight.has(i)).slice(0, Math.max(0, 4 - tab.inflight.size));
    if (!missing.length) return;
    for (const i of missing) tab.inflight.add(i);
    cx.spawn(async (cx) => {
      try {
        const out = await call("POST", `/clusters/${enc(tab.cluster)}/dashboards/render`, { id: tab.dash, range: tab.range, panels: missing, ...(tab.ctx ?? {}) });
        if (tab.gen === gen) for (const p of out.panels) tab.data[p.index] = p;
      } catch (e) {
        if (tab.gen === gen) for (const i of missing) tab.data[i] = { index: i, error: String(e.message ?? e), series: [] };
      } finally {
        for (const i of missing) tab.inflight.delete(i);
        cx.notify();
      }
    });
  }


  /** What an alert points at: an app, a workload, or the alert itself for a Prometheus alert. */
  openTarget(x, cx) {
    const s = this.state(x.cluster);
    if (!s.open) this.toggleCluster(x.cluster, cx);
    if (x.kind === "app") this.openApp(x.cluster, x.ns, x.name, cx);
    else if (x.kind === "workload") this.openWorkload(x.cluster, x.wkind, x.ns, x.name, cx);
    else if (x.kind === "alert" && x.alertname) this.openAlert(x, cx);
    else if (x.kind === "deploy") this.openDeploy(x.cluster, cx);
    else this.openOverview(x.cluster, cx);
  }

  /** A Prometheus alert: what fires, since when, its labels; `x` as the engine's target. */
  openAlert(x, cx) {
    const ns = x.ns ?? "";
    this.show({ kind: "alert", cluster: x.cluster, ns, alertname: x.alertname, severity: x.severity, instances: x.instances ?? null, title: x.alertname },
      (t) => t.kind === "alert" && t.cluster === x.cluster && t.ns === ns && t.alertname === x.alertname, cx);
    if (!this.alerts) checkAlerts(this, cx);
  }

  /** Where the repo's last commit is, this cluster's apps first. */
  openDeploy(cluster, cx) {
    this.show({ kind: "deploy", cluster, title: `deploy · ${this.deploys?.commit?.short ?? "HEAD"}` }, (t) => t.kind === "deploy" && t.cluster === cluster, cx);
    loadDeploys(this, cx, true);
  }

  /** The alert as the last check saw it, or null once it stopped firing. */
  liveAlert(tab) {
    return this.alerts?.alerts?.find((a) => a.cluster === tab.cluster && a.target?.kind === "alert"
      && a.target.alertname === tab.alertname && (a.target.ns ?? "") === tab.ns)?.target ?? null;
  }

  /** What an alert's labels name, `{name, open(cx)}`: a workload, else a pod; null for neither. */
  labeled(cluster, l) {
    const ns = l.namespace ?? l.exported_namespace;
    if (!ns) return null;
    const kinds = { deployment: "Deployment", statefulset: "StatefulSet", daemonset: "DaemonSet", cronjob: "CronJob" };
    const workload = (kind, name) => ({ kind, ns, name, open: (cx) => this.openWorkload(cluster, kind, ns, name, cx) });
    for (const [k, kind] of Object.entries(kinds)) if (l[k]) return workload(kind, l[k]);
    const rk = l.resource_kind, rn = l.resource_name;
    if (rk === "ReplicaSet" && rn) return workload("Deployment", rn.replace(/-[a-z0-9]+$/, ""));
    if (Object.values(kinds).includes(rk) && rn) return workload(rk, rn);
    const pod = rk === "Pod" ? rn : l.pod;
    if (!pod) return null;
    const owner = l.owner_kind && l.owner_name ? `${l.owner_kind}/${l.owner_name}` : null;
    return { kind: "Pod", ns, name: pod, open: (cx) => this.openPod(cluster, { namespace: ns, name: pod, owner }, cx) };
  }

  openAlerts(cx) {
    if (this.existing((x) => x.kind === "alerts", cx)) return;
    this.addTab({ kind: "alerts", title: "Alerts" }, cx);
    if (!this.alerts) checkAlerts(this, cx);
  }

  openAdd(cx) {
    if (this.existing((x) => x.kind === "add", cx)) return;
    this.loadContexts(this.addTab({ kind: "add", title: "Add a cluster", contexts: null }, cx), cx);
  }

  loadContexts(tab, cx) {
    cx.spawn(async (cx) => {
      try { tab.contexts = (await call("GET", "/contexts")).contexts; tab.error = null; }
      catch (e) { tab.error = String(e.message ?? e); }
      cx.notify();
    });
  }

  addCluster(tab, ctx, cx) {
    const name = shortName(ctx.name);
    tab.adding = ctx.name;
    cx.spawn(async (cx) => {
      try {
        await call("POST", "/clusters", { name, context: ctx.name, stage: ctx.stage });
        this.flash(`Added ${name} · discovering what it runs…`, cx);
        tab.watching = name;
        this.load(cx);
        this.loadContexts(tab, cx);
        this.state(name).open = true;
        this.loadOverview(name, cx);
      } catch (e) { tab.error = String(e.message ?? e); }
      finally { tab.adding = null; cx.notify(); }
    });
    cx.notify();
  }

  openHelp(cx) {
    if (this.existing((x) => x.kind === "help", cx)) return;
    this.addTab({ kind: "help", title: "Keys" }, cx);
  }

  // ── actions ───────────────────────────────────────────────────────────

  /** Runs `fn(confirm, cx)` at once on local/dev/test, after a click elsewhere, after the typed name on prod. */
  confirm(tab, label, fn, cx) {
    const c = this.cluster(tab.cluster);
    if (c?.safe) { fn(undefined, cx); return; }
    tab.confirming = { label, fn };
    if (c?.prod) { this.confirmInput.set_value(""); this.confirmInput.focus(); }
    cx.notify();
  }

  /** The engine connects Grafana (the admin login read from the cluster); the list then comes from it. */
  connectGrafana(tab, cx) {
    this.confirm(tab, "Connect Grafana", (confirm, cx) => {
      tab.grafana = { connecting: true };
      cx.spawn(async (cx) => {
        try {
          const out = await call("POST", `/clusters/${enc(tab.cluster)}/grafana/connect`, { confirm });
          tab.grafana = null;
          this.flash(`Grafana connected: ${out.dashboards} dashboards`, cx);
          this.load(cx);
          this.loadDashboards(tab.cluster, cx, true);
        } catch (e) { tab.grafana = { error: String(e.message ?? e) }; }
        cx.notify();
      });
      cx.notify();
    }, cx);
  }

  runConfirmed(tab, confirm, cx) {
    const a = tab.confirming;
    tab.confirming = null;
    if (a) a.fn(confirm, cx);
    cx.notify();
  }

  appAction(tab, action, cx, confirm) {
    cx.spawn(async (cx) => {
      try {
        await call("POST", `/clusters/${enc(tab.cluster)}/apps/${enc(tab.ns)}/${enc(tab.name)}/${action}`, { confirm, hard: false });
        this.flash(action === "sync" ? `Sync of ${tab.name} started` : `Argo CD compares ${tab.name} with git again`, cx);
        cx.timer.after(1500, (cx) => this.loadApp(tab, cx, true));
      } catch (e) { this.flash(String(e.message ?? e), cx); }
    });
  }

  restart(tab, confirm, cx) {
    cx.spawn(async (cx) => {
      try {
        await call("POST", `/clusters/${enc(tab.cluster)}/workloads/${tab.wkind}/${enc(tab.ns)}/${enc(tab.name)}/restart`, { confirm });
        this.flash(`Restarting ${tab.name}`, cx);
        cx.timer.after(1500, (cx) => this.loadWorkload(tab, cx));
      } catch (e) { this.flash(String(e.message ?? e), cx); }
    });
  }

  deletePod(tab, pod, confirm, cx) {
    cx.spawn(async (cx) => {
      try {
        await call("DELETE", `/clusters/${enc(tab.cluster)}/pods/${enc(pod.namespace)}/${enc(pod.name)}${confirm ? `?confirm=${enc(confirm)}` : ""}`);
        this.flash(`Deleted ${pod.name}`, cx);
        cx.timer.after(1000, (cx) => this.loadWorkload(tab, cx));
      } catch (e) { this.flash(String(e.message ?? e), cx); }
    });
  }

  loadWhy(tab, cx) {
    tab.why = { loading: true };
    const q = tab.kind === "app" ? `app=${enc(`${tab.ns}/${tab.name}`)}` : `kind=${tab.wkind}&ns=${enc(tab.ns)}&name=${enc(tab.name)}`;
    cx.spawn(async (cx) => {
      try { const out = await call("GET", `/clusters/${enc(tab.cluster)}/why?${q}`); tab.why = { report: out.report, text: out.text }; }
      catch (e) { tab.why = { error: String(e.message ?? e) }; }
      cx.notify();
    });
    cx.notify();
  }

  ask(tab, cx) {
    openAsk(this, tab, cx);
  }

  podMenu(tab, p, ev, cx) {
    openMenu(this, ev, [
      { label: "Logs", run: (cx) => this.openLogs(tab.cluster, tab.wkind, tab.ns, tab.name, p.name, cx) },
      { label: "Copy name", run: (cx) => this.copy(p.name, "the name", cx) },
      { label: "Copy `vigie logs` for an agent", run: (cx) => this.copy(`vigie -c ${tab.cluster} logs ${p.name} -n ${p.namespace}`, "the command", cx) },
      "-",
      { label: "Delete the pod…", danger: true, run: (cx) => this.confirm(tab, `Delete ${p.name}`, (confirm, cx) => this.deletePod(tab, p, confirm, cx), cx) },
    ], cx);
  }

  flash(message, cx) {
    this.toast = message;
    cx.timer.after(2500, (cx) => { this.toast = null; cx.notify(); });
    cx.notify();
  }

  copy(text, what, cx) {
    cx.write_to_clipboard(text);
    this.flash(`Copied ${what}`, cx);
  }

  font() {
    const s = settings();
    return { font_family: s.font_family ?? "JetBrains Mono", font_size: Math.max(11, (s.font_size ?? 13) - 1) };
  }

  button(id, label, onClick, { t, primary = false, disabled = false, color } = {}) {
    return div().id(id).h(26).px(10).flex().items_center().rounded(6).text_size(12).flex_none()
      .bg(primary && !disabled ? t.solid : t.raised).text_color(disabled ? t.dim : primary ? t.solid_foreground : color ?? t.foreground)
      .when(!disabled, (e) => e.cursor_pointer().hover((s) => s.opacity(0.85)).on_click((_e, cx) => onClick(cx)))
      .child(label);
  }

  /** What's attached for an agent, waiting while you look elsewhere. */
  attachedBar(tab, t) {
    const items = draft().items;
    return h_flex().h(36).flex_none().px(12).gap(8).items_center().border_t(1).border_color(t.border).bg(t.raised).text_size(12)
      .child(div().text_color(t.accent).child(`📎 ${items.length} attached`))
      .child(div().flex_1().min_w(0).truncate().text_color(t.muted).child(items.map((x) => x.title).join(" · ")))
      .child(this.button("vigie-attached-ask", tab?.cluster ? "Ask, with this view" : "Ask", (cx) => { if (tab) openAsk(this, tab, cx); }, { t, primary: true, disabled: !tab }))
      .child(this.button("vigie-attached-clear", "Clear", (cx) => clearDraft(cx), { t }));
  }

  // ── tree ──────────────────────────────────────────────────────────────

  /**
   * The tree: each cluster, its overview, pinned items, this repo's apps, then Argo CD apps and
   * namespaces. A long section starts closed and still shows what needs a look; hidden items
   * stay out unless asked for. Filtering searches everything.
   */
  treeRows() {
    const out = [], f = this.filter, has = (s) => !f || String(s).toLowerCase().includes(f);
    const COLLAPSE_OVER = 8;
    for (const c of this.clusters ?? []) {
      const s = this.state(c.name);
      out.push({ key: `c${SEP}${c.name}`, depth: 0, type: "cluster", c, s });
      if (!s.open) continue;
      if (s.error && !s.overview) { out.push({ key: `e${SEP}${c.name}`, depth: 1, type: "error", text: s.error }); continue; }
      if (!s.overview) { out.push({ key: `l${SEP}${c.name}`, depth: 1, type: "note", text: "Loading…" }); continue; }
      const o = s.overview, p = prefs(c.name);
      const appId = (a) => `app:${a.namespace}/${a.name}`, nsId = (n) => `ns:${n.name}`;
      const appBad = (a) => a.health !== "Healthy" || a.sync !== "Synced";
      const problems = (o.problem_workloads?.length ?? 0) + (o.apps ?? []).filter(appBad).length;
      if (!f) out.push({ key: `o${SEP}${c.name}`, depth: 1, type: "overview", problems });
      const appRow = (a) => ({ key: `a${SEP}${c.name}${SEP}${a.namespace}${SEP}${a.name}`, depth: 1, type: "app", a, pinned: p.pins.includes(appId(a)) });
      const nsRows = (n) => {
        const open = s.nsOpen.has(n.name) || Boolean(f);
        const rows = [{ key: `n${SEP}${c.name}${SEP}${n.name}`, depth: 1, type: "ns", n, open, pinned: p.pins.includes(nsId(n)) }];
        if (!open) return rows;
        const w = s.workloads[n.name];
        if (!w?.list) return [...rows, { key: `l${SEP}${c.name}${SEP}${n.name}`, depth: 2, type: w?.error ? "error" : "note", text: w?.error ?? "Loading…" }];
        return [...rows, ...w.list.filter((x) => has(x.name) || has(n.name)).map((x) => ({ key: `w${SEP}${c.name}${SEP}${x.kind}${SEP}${x.namespace}${SEP}${x.name}`, depth: 2, type: "workload", w: x }))];
      };
      const apps = (o.apps ?? []).filter((a) => has(a.name));
      const nss = (o.namespaces ?? []).filter((n) => has(n.name) || (f && (s.workloads[n.name]?.list ?? []).some((w) => has(w.name))));

      // Pinned: views, apps, namespaces and workloads you keep at hand.
      if (!f && (p.pins.length || p.views.length)) {
        const pinnedApps = apps.filter((a) => p.pins.includes(appId(a)));
        const pinnedNs = nss.filter((n) => p.pins.includes(nsId(n)));
        const pinnedW = p.pins.filter((x) => x.startsWith("w:")).map((x) => x.slice(2).split("/"));
        if (pinnedApps.length + pinnedNs.length + pinnedW.length + p.views.length) {
          out.push({ key: `h${SEP}${c.name}${SEP}pins`, depth: 1, type: "section", text: "Pinned" });
          p.views.forEach((v, i) => out.push({ key: `v${SEP}${c.name}${SEP}${i}`, depth: 1, type: "view", v }));
          out.push(...pinnedApps.map(appRow));
          for (const [kind, ns, name] of pinnedW) out.push({ key: `w${SEP}${c.name}${SEP}${kind}${SEP}${ns}${SEP}${name}`, depth: 1, type: "workload", pinned: true, w: (s.workloads[ns]?.list ?? []).find((x) => x.kind === kind && x.name === name) ?? { kind, namespace: ns, name, problems: [], ready: "?", desired: "?" } });
          for (const n of pinnedNs) out.push(...nsRows(n));
        }
      }
      const shown = (id) => f || !p.pins.includes(id);
      const ours = apps.filter((a) => a.ours && shown(appId(a)));
      if (ours.length) {
        out.push({ key: `h${SEP}${c.name}${SEP}ours`, depth: 1, type: "section", text: this.repo ? `${this.repo.name} · this repo` : "This repo" });
        out.push(...ours.map(appRow));
        const mine = (this.deploys?.follows ?? []).filter((x) => x.cluster === c.name);
        if (mine.length && !f) out.push({ key: `d${SEP}${c.name}`, depth: 1, type: "deploy", f: worst(mine) });
      }

      // A section: everything when open; when closed, what needs a look and how many more.
      const section = (id, label, items, bad, rows, noun) => {
        const hidden = f ? [] : items.filter((x) => p.hidden.includes(x.id));
        const visible = f ? items : items.filter((x) => !p.hidden.includes(x.id));
        if (!visible.length && !hidden.length) return;
        const open = Boolean(f) || (p.sections[id] ?? visible.length <= COLLAPSE_OVER);
        out.push({ key: `h${SEP}${c.name}${SEP}${id}`, depth: 1, type: "section", text: `${label} · ${visible.length}`, toggle: !f, open });
        const show = open ? visible : visible.filter((x) => bad(x.item));
        for (const x of show) out.push(...rows(x.item));
        const rest = visible.length - show.length;
        if (rest > 0) out.push({ key: `m${SEP}${c.name}${SEP}${id}`, depth: 1, type: "more", text: show.length ? `${rest} more, all fine` : `${rest} ${noun}, all fine` });
        if (hidden.length && (open || p.sections[`${id}:hidden`])) {
          const showHidden = Boolean(p.sections[`${id}:hidden`]);
          out.push({ key: `x${SEP}${c.name}${SEP}${id}`, depth: 1, type: "more", text: showHidden ? `hide the ${hidden.length} hidden again` : `${hidden.length} hidden` });
          if (showHidden) for (const x of hidden) out.push(...rows(x.item).map((r) => ({ ...r, hiddenItem: true })));
        }
      };
      section("apps", "Argo CD apps", apps.filter((a) => !a.ours && shown(appId(a))).map((a) => ({ id: appId(a), item: a })), appBad, (a) => [appRow(a)], "apps");
      section("ns", "Namespaces", nss.filter((n) => shown(nsId(n))).map((n) => ({ id: nsId(n), item: n })), (n) => n.problems > 0, nsRows, "namespaces");
    }
    return out;
  }

  /** Right-click items shared by apps, namespaces and workloads: pin, hide. */
  keepItems(cluster, id) {
    const p = prefs(cluster);
    return [
      "-",
      { label: p.pins.includes(id) ? "Unpin" : "Pin to the top", run: (cx) => { toggleIn(cluster, "pins", id); cx.notify(); } },
      !id.startsWith("w:") && { label: p.hidden.includes(id) ? "Show again" : "Hide", run: (cx) => { toggleIn(cluster, "hidden", id); cx.notify(); } },
    ];
  }

  clickTree(key, cx) {
    const [type, name, a, b, d] = key.split(SEP);
    if (["h", "m", "x"].includes(type)) { this.treeSel = key; this.treeHandle.focus(); }
    if (type === "h" || type === "m") {
      const row = this.treeRows().find((r) => r.key === key.replace(/^m/, "h"));
      if (row?.toggle || type === "m") setSection(name, a, type === "m" ? true : !row.open);
      cx.notify();
      return;
    }
    if (type === "v") {
      const v = prefs(name).views[Number(a)];
      this.treeSel = key; this.treeHandle.focus();
      if (v) this.openView(v.spec, cx);
      return;
    }
    if (type === "x") { const p = prefs(name); setSection(name, `${a}:hidden`, !p.sections[`${a}:hidden`]); cx.notify(); return; }
    if (type === "e") { this.copy(this.state(name).error ?? "", "the error", cx); return; }
    if (["c", "o", "a", "n", "w", "h", "m", "x", "v", "d"].includes(type)) { this.treeSel = key; this.treeHandle.focus(); }
    if (type === "c") this.toggleCluster(name, cx);
    else if (type === "o") this.openOverview(name, cx);
    else if (type === "d") this.openDeploy(name, cx);
    else if (type === "a") this.openApp(name, a, b, cx);
    else if (type === "n") {
      const s = this.state(name);
      if (s.nsOpen.has(a)) s.nsOpen.delete(a);
      else { s.nsOpen.add(a); if (!s.workloads[a]?.list) this.loadNamespace(name, a, cx); }
      cx.notify();
    } else if (type === "w") this.openWorkload(name, a, b, d, cx);
  }

  treeItems(key) {
    const [type, name, a, b, d] = key.split(SEP);
    if (type === "c") {
      const c = this.cluster(name);
      return [
        { label: "Overview", run: (cx) => this.openOverview(name, cx) },
        c?.metrics && { label: "Metrics (PromQL)", run: (cx) => this.openQuery(name, "promql", cx) },
        c?.logs && { label: "Logs query", run: (cx) => this.openQuery(name, "logql", cx) },
        (c?.metrics || c?.grafana) && { label: "Grafana dashboards", run: (cx) => this.openDashboards(name, cx) },
        { label: "Discover again", run: (cx) => this.rediscover(name, cx) },
        "-",
        { label: "Copy name", run: (cx) => this.copy(name, "the name", cx) },
        { label: "Remove from vigie", danger: true, run: (cx) => this.removeCluster(name, cx) },
      ];
    }
    if (type === "a") {
      return [
        { label: "Open", run: (cx) => this.openApp(name, a, b, cx) },
        { label: "Why?", run: (cx) => { this.openApp(name, a, b, cx); const t = this.activeTab(); if (t) this.loadWhy(t, cx); } },
        { label: "Copy name", run: (cx) => this.copy(b, "the name", cx) },
        { label: "Copy `vigie why` for an agent", run: (cx) => this.copy(`vigie -c ${name} why ${b}`, "the command", cx) },
        ...this.keepItems(name, `app:${a}/${b}`),
      ];
    }
    if (type === "w") {
      return [
        { label: "Open", run: (cx) => this.openWorkload(name, a, b, d, cx) },
        { label: "Logs", run: (cx) => this.openLogs(name, a, b, d, null, cx) },
        { label: "Copy name", run: (cx) => this.copy(d, "the name", cx) },
        { label: "Copy `vigie why` for an agent", run: (cx) => this.copy(`vigie -c ${name} why ${shortKind(a)}/${d} -n ${b}`, "the command", cx) },
        ...this.keepItems(name, `w:${a}/${b}/${d}`),
      ];
    }
    if (type === "n") return [{ label: "Copy name", run: (cx) => this.copy(a, "the name", cx) }, ...this.keepItems(name, `ns:${a}`)];
    if (type === "v") {
      const v = prefs(name).views[Number(a)];
      return v ? [{ label: "Open", run: (cx) => this.openView(v.spec, cx) }, { label: "Unpin", run: (cx) => { toggleView(name, v); cx.notify(); } }] : [];
    }
    return [];
  }

  treeRow(r, t) {
    const base = h_flex().id(r.key).h(TREE_ROW).flex_none().pl(8 + r.depth * 14).pr(8).gap(6).items_center().rounded(5).when(Boolean(r.hiddenItem), (e) => e.opacity(0.55));
    const chevron = (open) => div().w(10).flex_none().text_size(9).text_color(t.dim).child(open ? "▾" : "▸");
    const sel = (el) => (this.treeSel !== r.key ? el : this.treeHandle.is_focused?.() ? el.bg(t.selected).border_1().border_color(t.accent) : el.border_1().border_color(t.border));
    if (r.type === "cluster") {
      const { c, s } = r, o = s.overview;
      const bad = o ? (o.problem_workloads?.length ?? 0) + (o.apps ?? []).filter((a) => a.health !== "Healthy").length : 0;
      return sel(base).child(chevron(s.open)).child(div().w(8).h(8).flex_none().rounded(4).bg(stageColor(t, c.stage)))
        .child(div().font_semibold().truncate().child(c.name))
        .child(div().flex_1().min_w(0).truncate().text_size(11).text_color(t.dim).child(c.context))
        .when(bad > 0, (e) => e.child(div().text_size(10.5).text_color(t.ansi1).child(`${bad} ✗`)))
        .when(s.loading, (e) => e.child(div().text_size(10).text_color(t.dim).child("…")))
        .when(Boolean(c.discovering), (e) => e.child(div().text_size(10).text_color(t.dim).child("discovering…")))
        .when(Boolean(c.discovery_error), (e) => e.child(div().id(`vigie-derr-${c.name}`).text_size(10).text_color(t.ansi1).child("discovery failed").tooltip(c.discovery_error)))
        .child(div().text_size(10).text_color(stageColor(t, c.stage)).child(c.stage));
    }
    if (r.type === "section") {
      return h_flex().id(r.key).h(TREE_ROW).flex_none().pl(8 + r.depth * 14).pr(8).gap(4).items_end().pb(3).text_size(10.5).text_color(t.dim)
        .when(Boolean(r.toggle), (e) => e.cursor_pointer().hover((s) => s.text_color(t.foreground)).child(div().w(10).text_size(9).child(r.open ? "▾" : "▸")))
        .child(r.text);
    }
    if (r.type === "deploy") {
      const cur = this.activeTab(), open = cur?.kind === "deploy" && cur.cluster === r.key.split(SEP)[1];
      return sel(base).when(open && this.treeSel !== r.key, (e) => e.bg(t.selected)).child(div().w(10).flex_none())
        .child(div().w(12).flex_none().text_color(t.accent).child("⇡"))
        .child(div().font_family(this.font().font_family).text_size(11.5).text_color(t.muted).child(this.deploys.commit.short))
        .child(div().flex_1().min_w(0).truncate().text_size(11.5).text_color(t.dim).child(this.deploys.commit.subject))
        .child(div().text_size(10.5).text_color(stateColor(t, r.f.state)).child(shortState(r.f)));
    }
    if (r.type === "view") {
      const glyph = { logs: "≡", dashboard: "▦", query: "∿", app: "◆", workload: "▣", overview: "◉", object: "{}", dashboards: "▦" }[r.v.spec.kind] ?? "·";
      return sel(base).child(div().w(10).flex_none())
        .child(div().w(12).flex_none().text_color(t.accent).child(glyph))
        .child(div().flex_1().min_w(0).truncate().child(r.v.title));
    }
    if (r.type === "more") {
      return h_flex().id(r.key).h(TREE_ROW).flex_none().pl(8 + (r.depth + 1) * 14).items_center().text_size(11).text_color(t.dim).cursor_pointer()
        .hover((s) => s.text_color(t.accent)).child(r.text);
    }
    if (r.type === "overview") {
      const open = this.activeTab()?.kind === "overview" && this.activeTab()?.cluster === r.key.split(SEP)[1];
      return sel(base).when(open && this.treeSel !== r.key, (e) => e.bg(t.selected)).child(div().w(10).flex_none())
        .child(div().text_color(t.accent).child("◉")).child(div().flex_1().child("Needs a look"))
        .child(div().text_size(11).text_color(r.problems ? t.ansi1 : t.ansi2).child(r.problems ? String(r.problems) : "all good"));
    }
    if (r.type === "app") {
      const a = r.a, cur = this.activeTab();
      const open = cur?.kind === "app" && cur.name === a.name && cur.ns === a.namespace;
      return sel(base).when(open && this.treeSel !== r.key, (e) => e.bg(t.selected)).child(div().w(10).flex_none())
        .child(div().w(8).h(8).flex_none().rounded(4).bg(healthColor(t, a.health)))
        .child(div().flex_1().min_w(0).truncate().child(a.name))
        .when(a.sync !== "Synced", (e) => e.child(div().text_size(10.5).text_color(healthColor(t, a.sync)).child(a.sync === "OutOfSync" ? "out of sync" : a.sync.toLowerCase())))
        .when(a.health !== "Healthy", (e) => e.child(div().text_size(10.5).text_color(healthColor(t, a.health)).child(a.health.toLowerCase())));
    }
    if (r.type === "ns") {
      return sel(base).child(chevron(r.open)).child(div().text_color(t.muted).child("◫")).child(div().flex_1().min_w(0).truncate().child(r.n.name))
        .when(r.n.problems > 0, (e) => e.child(div().text_size(10.5).text_color(t.ansi1).child(`${r.n.problems} ✗`)))
        .child(div().text_size(11).text_color(t.dim).child(String(r.n.pods)));
    }
    if (r.type === "workload") {
      const w = r.w, cur = this.activeTab();
      const open = cur?.kind === "workload" && cur.name === w.name && cur.ns === w.namespace && cur.wkind === w.kind;
      const glyph = { Deployment: "▣", StatefulSet: "▤", DaemonSet: "▥", CronJob: "◷" }[w.kind] ?? "▢";
      return sel(base).when(open && this.treeSel !== r.key, (e) => e.bg(t.selected)).child(div().w(10).flex_none())
        .child(div().text_color(w.problems.length ? t.ansi1 : t.ansi4).child(glyph))
        .child(div().flex_1().min_w(0).truncate().child(w.name))
        .child(div().text_size(11).text_color(w.problems.length ? t.ansi1 : t.dim).child(w.kind === "CronJob" ? (w.problems[0] ?? "cron") : `${w.ready}/${w.desired}`));
    }
    return base.child(div().flex_1().min_w(0).truncate().text_size(11).text_color(r.type === "error" ? t.ansi1 : t.dim).child(r.text))
      .when(r.type === "error", (e) => e.cursor_pointer().tooltip(`${r.text}\n\nClick to copy`));
  }

  treeKey(e, cx) {
    if (menuKey(this, e, cx)) return;
    const k = e.keystroke, rows = this.treeRows();
    const pickable = rows.filter((r) => ["cluster", "overview", "app", "ns", "workload", "more", "view", "deploy"].includes(r.type) || (r.type === "section" && r.toggle));
    if (!pickable.length) return;
    const i = pickable.findIndex((r) => r.key === this.treeSel), cur = pickable[i];
    const go = (j) => { const r = pickable[Math.max(0, Math.min(pickable.length - 1, j))]; this.treeSel = r.key; this.treeScroll.scroll_to_item(rows.indexOf(r)); };
    if (k === "down") go(i < 0 ? 0 : i + 1);
    else if (k === "up") go(i < 0 ? 0 : i - 1);
    else if (!cur) return;
    else if (k === "right") {
      if (cur.type === "cluster" && !cur.s.open) this.toggleCluster(cur.c.name, cx);
      else if (cur.type === "ns" && !cur.open) this.clickTree(cur.key, cx);
      else go(i + 1);
    } else if (k === "left") {
      if (cur.type === "cluster" && cur.s.open) this.toggleCluster(cur.c.name, cx);
      else if (cur.type === "ns" && cur.open && !this.filter) this.clickTree(cur.key, cx);
      else go(pickable.findLastIndex((r, j) => j < i && r.depth < cur.depth));
    } else if (k === "enter") { this.clickTree(cur.key, cx); this.treeHandle.focus(); }
    else if (k === "/") this.filterInput.focus();
    else if (k === "?" || k === "shift-/") this.openHelp(cx);
    else if (k === "shift-enter" || k === "shift-f10" || k === "menu") {
      const o = this.origin ?? { x: 0, y: 0 };
      openMenu(this, { position: { x: o.x + 24, y: o.y + 90 } }, this.treeItems(cur.key), cx);
    } else return;
    cx.stop_propagation();
    cx.notify();
  }

  refocus(cx) {
    if (this.treeSel) this.treeHandle.focus();
    else this.handle.focus();
    cx.notify();
  }

  sidebar(t) {
    const rows = this.treeRows();
    const empty = this.error ?? (this.clusters ? "No cluster yet." : "Loading…");
    return v_flex().size_full().border_r(1).border_color(t.border)
      .child(h_flex().h(36).flex_none().px(12).gap(8).items_center().border_b(1).border_color(t.border)
        .child(svg("mods/vigie/vigie.svg").size(14).text_color(t.muted))
        .child(div().font_semibold().child("Clusters"))
        .child(div().flex_1().min_w(0).truncate().text_size(11).text_color(t.dim).child(this.repo?.name ?? ""))
        .child(div().id("vigie-alerts-open").px(6).rounded(5).cursor_pointer().hover((s) => s.bg(t.hover).text_color(t.foreground))
          .text_color((this.alerts?.alerts ?? []).length ? t.ansi1 : t.dim).tooltip("Alerts")
          .on_click((_e, cx) => this.openAlerts(cx)).child((this.alerts?.alerts ?? []).length ? `● ${this.alerts.alerts.length}` : "○"))
        .child(div().id("vigie-add").px(6).rounded(5).text_color(t.dim).cursor_pointer().hover((s) => s.bg(t.hover).text_color(t.foreground))
          .tooltip("Add a cluster").on_click((_e, cx) => this.openAdd(cx)).child("+"))
        .child(div().id("vigie-help-open").px(6).rounded(5).text_color(t.dim).cursor_pointer().hover((s) => s.bg(t.hover).text_color(t.foreground))
          .on_click((_e, cx) => this.openHelp(cx)).child("?"))
        .child(div().id("vigie-refresh").px(6).rounded(5).text_color(t.dim).cursor_pointer().hover((s) => s.bg(t.hover).text_color(t.foreground))
          .on_click((_e, cx) => this.load(cx)).child("↻")))
      .child(h_flex().h(34).flex_none().mx(8).my(6).px(10).items_center().rounded(8).border_1().border_color(t.border).key_context("VigieFilter")
        .child(Input.new(this.filterInput).flex_1().h_full().text_size(12).text_color(t.foreground)))
      .when(Boolean(this.update) && this.dismissedUpdate !== this.update, (e) => e.child(this.updateBar(t)))
      .when(!rows.length, (e) => e.child(v_flex().p(12).gap(10).text_size(12).text_color(this.error ? t.ansi1 : t.dim).child(copyable("vigie-empty", empty))
        .when(Boolean(this.clusters) && !this.error, (e) => e.child(h_flex().child(this.button("vigie-first-add", "+ Add a cluster", (cx) => this.openAdd(cx), { t, primary: true }))))))
      .when(rows.length > 0, (e) => e.child(div().id("vigie-tree-wrap").flex_1().min_h(0).relative().px(4).text_size(12.5)
        .track_focus(this.treeHandle).on_key_down((e, cx) => this.treeKey(e, cx))
        .child(v_virtual_list("vigie-tree", rows.length, TREE_ROW, (i) => rows[i].key, (range) => rows.slice(range.start, range.end).map((r) => this.treeRow(r, t)))
          .size_full().track_scroll(this.treeScroll).on_item_click((key, cx) => this.clickTree(key, cx))
          .on_item_secondary_click((key, e, cx) => { this.treeSel = key; openMenu(this, e, this.treeItems(key), cx); }))
        .child(Scrollbar.vertical("vigie-tree").absolute().inset_0())));
  }

  /** A newer vigie is out: one click updates it here (the panel and the engine follow). */
  updateBar(t) {
    const link = (id, label, click) => div().id(id).px(6).py(2).rounded(5).text_size(12).cursor_pointer()
      .hover((s) => s.bg(t.hover)).on_click((_e, cx) => click(cx)).child(label);
    const u = this.updating;
    return v_flex().mx(8).mb(6).px(10).py(5).gap(4).rounded(7).bg(t.raised).text_size(12)
      .child(h_flex().gap(6).items_center()
        .child(div().flex_1().min_w(0).truncate().text_color(u?.error ? t.ansi1 : t.foreground)
          .child(u?.error ? `updating to ${this.update} failed` : u ? `updating to ${this.update}…` : `vigie ${this.update} is out`))
        .when(!u || u.error, (e) => e.child(link("vigie-update", u?.error ? "Retry" : "Update", (cx) => this.runUpdate(cx))))
        .when(!u, (e) => e.child(link("vigie-update-later", "Later", (cx) => { this.dismissedUpdate = this.update; cx.notify(); }))))
      .when(Boolean(u?.error), (e) => e.child(copyable("vigie-update-error", u.error)));
  }

  /** `vigie update` run from here: the installer's updater (or cargo), then the engine restarts and
   *  herdr reloads this panel. */
  runUpdate(cx) {
    this.updating = {};
    cx.notify();
    cx.spawn(async (cx) => {
      const r = await exec("vigie", ["update"], { timeout: 600000 }).catch((e) => ({ code: -1, stderr: String(e.message ?? e) }));
      const out = `${r.stderr ?? ""}\n${r.stdout ?? ""}`.trim();
      this.updating = r.code === 0 ? null : { error: out.split("\n").slice(-6).join("\n") || `vigie update exited with ${r.code}` };
      if (r.code === 0) this.update = null;
      cx.notify();
      if (r.code === 0) this.load(cx, true);
    });
  }

  tabStrip(t) {
    return h_flex().id("vigie-tabs").h(36).flex_none().px(6).gap(4).items_center().border_b(1).border_color(t.border).overflow_x_scroll()
      .children(this.tabs.map((tab) => {
        const on = tab.id === this.active, c = this.cluster(tab.cluster);
        return h_flex().id(`vigie-tab-${tab.id}`).h(26).px(8).gap(6).items_center().rounded(6).flex_none().cursor_pointer()
          .bg(on ? t.selected : t.background).hover((s) => s.bg(on ? t.selected : t.hover))
          .on_click((_e, cx) => { this.active = tab.id; cx.notify(); })
          .on_mouse_down("right", (e, cx) => openMenu(this, e, [
            { label: "Close", run: (cx) => this.closeTab(tab.id, cx) },
            { label: "Close the others", disabled: this.tabs.length < 2, run: (cx) => { for (const x of [...this.tabs]) if (x.id !== tab.id) this.closeTab(x.id, cx); } },
          ], cx))
          .child(div().w(6).h(6).rounded(3).bg(c ? stageColor(t, c.stage) : t.dim))
          .child(div().text_size(12).text_color(on ? t.foreground : t.muted).child(tab.title))
          .child(div().id(`vigie-close-${tab.id}`).px(3).rounded(3).text_size(11).text_color(t.dim).hover((s) => s.bg(t.hover).text_color(t.foreground))
            .on_click((_e, cx) => { cx.stop_propagation(); this.closeTab(tab.id, cx); }).child("✕"));
      }));
  }

  empty(t) {
    return v_flex().size_full().items_center().justify_center().gap(10).text_color(t.dim).text_size(13)
      .child(svg("mods/vigie/vigie.svg").size(36).text_color(t.border))
      .child(div().child(this.clusters === null ? (this.error ? "vigie isn't reachable" : "Loading…") : this.clusters.length ? "Open a cluster, an app or a workload from the tree" : "No cluster yet"))
      .when(this.clusters !== null, (e) => e.child(h_flex().gap(6)
        .children((this.clusters ?? []).slice(0, 6).map((c) => this.button(`vigie-start-${c.name}`, c.name, (cx) => { if (!this.state(c.name).open) this.toggleCluster(c.name, cx); this.openOverview(c.name, cx); }, { t })))
        .child(this.button("vigie-empty-add", "+ Add a cluster", (cx) => this.openAdd(cx), { t, primary: !this.clusters?.length }))));
  }

  render(cx) {
    const t = theme(), tab = this.activeTab();
    if (this.statusMode) return v_flex().id("vigie-root").size_full().text_color(t.foreground).child(statusBody(this, t));
    return v_flex().id("vigie-root").relative().size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(13)
      .track_focus(this.handle)
      .on_action("vigie_ask_cancel", (_e, cx) => { const x = this.activeTab(); if (x) closeAsk(this, x, cx); })
      .on_action("vigie_ask_next", (_e, cx) => { const a = this.activeTab()?.ask; if (a) { nextTarget(this, a); cx.notify(); } })
      .on_action("vigie_confirm_cancel", (_e, cx) => { const x = this.activeTab(); if (x) { x.confirming = null; cx.notify(); } })
      .on_action("vigie_filter_clear", (_e, cx) => { this.filterInput.set_value(""); this.filter = ""; cx.notify(); })
      .on_action("vigie_filter_down", (_e, cx) => { const first = this.treeRows().find((r) => ["app", "workload", "ns", "cluster"].includes(r.type)); if (first) { this.treeSel = first.key; this.treeHandle.focus(); cx.notify(); } })
      .on_mouse_down("left", (e) => { this.mods = e.modifiers ?? null; })
      .on_mouse_down("right", (e) => {
        if (e.local_position && e.bounds) this.origin = { x: e.position.x - e.local_position.x, y: e.position.y - e.local_position.y, width: e.bounds.width, height: e.bounds.height };
      })
      .on_key_down((e, cx) => {
        const k = e.keystroke, cur = this.activeTab();
        this.mods = null;
        if (menuKey(this, e, cx)) return;
        if ((k === "cmd-w" || k === "ctrl-w") && cur) this.closeTab(cur.id, cx);
        else if (/^(alt-page(up|down)|(ctrl|cmd)-shift-[[\]{}]|(ctrl|cmd)-[{}])$/.test(k)) this.cycleTab(/down|]|}/.test(k) ? 1 : -1, cx);
        else if (k === "f1") this.openHelp(cx);
        else if (k === "escape" && cur?.trail?.length && !cur.ask && !cur.confirming) this.back(cur, cur.trail.length - 1, cx);
        else return;
        cx.stop_propagation();
      })
      .child(h_resizable("vigie-main").flex_1().min_h(0)
        .child(resizable_panel().size(290).size_range(180, 600).child(this.sidebar(t)))
        .child(resizable_panel().child(v_flex().size_full().min_h(0)
          .child(this.tabStrip(t))
          .when(Boolean(tab && this.viewSpec(tab)), (e) => e.child(this.breadcrumb(tab, t)))
          .child(div().flex_1().min_h(0)
            .when(!tab, (e) => e.child(this.empty(t)))
            .when(tab?.kind === "overview", (e) => e.child(overviewBody(this, tab, t)))
            .when(tab?.kind === "app", (e) => e.child(appBody(this, tab, t)))
            .when(tab?.kind === "workload", (e) => e.child(workloadBody(this, tab, t)))
            .when(tab?.kind === "logs", (e) => e.child(logsBody(this, tab, t)))
            .when(tab?.kind === "query", (e) => e.child(queryBody(this, tab, t)))
            .when(tab?.kind === "object", (e) => e.child(objectBody(this, tab, t)))
            .when(tab?.kind === "alert", (e) => e.child(alertBody(this, tab, t)))
            .when(tab?.kind === "deploy", (e) => e.child(deployBody(this, tab, t)))
            .when(tab?.kind === "add", (e) => e.child(addBody(this, tab, t)))
            .when(tab?.kind === "help", (e) => e.child(helpBody(this, t)))
            .when(tab?.kind === "dashboards", (e) => e.child(dashboardsBody(this, tab, t)))
            .when(tab?.kind === "alerts", (e) => e.child(alertsBody(this, tab, t)))
            .when(tab?.kind === "dashboard", (e) => e.child(dashboardBody(this, tab, t))))
          .when(Boolean(draft()?.items?.length) && !tab?.ask, (e) => e.child(this.attachedBar(tab, t))))))
      .when(Boolean(this.ctx), (e) => e.child(menuLayer(this, t, settings().zoom ?? 1)))
      .when(Boolean(this.toast), (e) => e.child(div().absolute().bottom(14).right(14).px(12).py(6).rounded(8).bg(t.popover).border_1().border_color(t.border).text_size(12).child(this.toast)));
  }
}
