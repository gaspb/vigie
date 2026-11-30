// Alerts in herdr: every copy of the panel (and the status bar item) checks what's wrong once a
// minute; what wasn't wrong at the last check posts a toast, plays herdr's sound on the stages
// set for it, and counts on the Dock badge. Copies share what they've seen, so one alert shows
// once. The first check only learns what's already wrong.
import { div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { notify, playSound, setBadge, shared, setShared, appHome, readTextFile, writeTextFile, run, checking } from "herdr";
import { call } from "./api.js";
import { stageColor } from "./views.js";

const SEEN = "vigie.alerts";
const AT_ONCE = 4;

/** Checks now, unless a check is running; `view.alerts` keeps the last answer. */
export function checkAlerts(view, cx) {
  if (view.alertsBusy || checking()) return;
  view.alertsBusy = true;
  cx.spawn(async (cx) => {
    try {
      const out = await call("GET", `/alerts?cwd=${encodeURIComponent(view.folder() ?? "")}`);
      view.alerts = out;
      if (out.enabled) announce(out);
      setBadge(out.enabled && out.alerts.length ? String(out.alerts.length) : null);
    } catch (e) { view.alerts = { error: String(e.message ?? e), alerts: [] }; }
    finally { view.alertsBusy = false; cx.notify(); }
  });
}

function open(a) {
  return { name: "tab.new", args: { mod: "vigie", name: "Clusters", props: { open: { cluster: a.cluster, ...a.target } } } };
}

function announce(out) {
  const before = shared(SEEN);
  const now = {};
  for (const a of out.alerts) now[a.key] = { title: a.title, told: Boolean(before?.[a.key]?.told) };
  // A cluster that didn't answer this time keeps what it had: unknown isn't resolved.
  const silent = new Set(Object.keys(out.errors ?? {}));
  for (const [key, was] of Object.entries(before ?? {})) if (silent.has(key.split(":")[0])) now[key] ??= was;
  if (!before) { setShared(SEEN, now); return; }
  const fresh = out.alerts.filter((a) => !before[a.key]);
  for (const a of fresh) now[a.key].told = true;
  setShared(SEEN, now);
  if (fresh.length > AT_ONCE) {
    const clusters = [...new Set(fresh.map((a) => a.cluster))].join(", ");
    notify({ title: `${fresh.length} new problems on ${clusters}`, body: fresh.slice(0, 3).map((a) => a.title).join(" · "), level: "error", action: open(fresh[0]) });
  } else {
    for (const a of fresh) notify({ title: a.title, body: a.body, level: a.level, action: open(a) });
  }
  if (fresh.some((a) => a.sound)) playSound("blocked");
  if (out.resolved) {
    for (const [key, was] of Object.entries(before)) {
      if (!now[key] && was.told) notify({ title: `Resolved: ${was.title}`, level: "success" });
    }
  }
}

// ── the status bar item ──────────────────────────────────────────────────

/** The compact view for a layout block: each alerting cluster and its count, or all clear. */
export function statusBody(view, t) {
  const list = view.alerts?.alerts ?? [];
  const by = new Map();
  for (const a of list) by.set(a.cluster, [...(by.get(a.cluster) ?? []), a]);
  const openPanel = () => run("tab.new", { mod: "vigie", name: "Clusters", props: { tab: "alerts" } });
  return h_flex().id("vigie-status").size_full().px(10).gap(10).items_center().justify_end().text_size(11.5).cursor_pointer()
    .hover((s) => s.bg(t.hover)).on_click(() => openPanel())
    .when(Boolean(view.alerts?.error), (e) => e.child(div().text_color(t.dim).child("vigie: not reachable")))
    .when(!view.alerts?.error && !list.length, (e) => e.child(div().text_color(t.dim).child(view.alerts ? "clusters ✓" : "clusters …")))
    .children([...by.entries()].map(([cluster, xs]) => h_flex().gap(5).items_center()
      .child(div().w(7).h(7).rounded(4).bg(stageColor(t, xs[0].stage)))
      .child(div().text_color(t.foreground).child(cluster))
      .child(div().text_color(xs.some((a) => a.level === "error") ? t.ansi1 : t.ansi3).child(`${xs.length} ✗`))));
}

// ── the alerts tab ───────────────────────────────────────────────────────

const SHIPPED = ["main", "terminals", "win98"];
const BLOCK = "vigie-status";

function findParent(node, pred, parent = null) {
  if (!node || typeof node !== "object") return null;
  if (pred(node)) return { node, parent };
  for (const c of node.children ?? []) {
    const hit = findParent(c, pred, node);
    if (hit) return hit;
  }
  return null;
}

/** Whether the current layout has vigie's item. */
export async function statusInLayout() {
  const text = await readTextFile(`${appHome()}/layouts/${String(shared("layout") ?? "main")}.json`);
  return Boolean(text?.includes(`"${BLOCK}"`));
}

/** Puts vigie's item beside herdr's status bar in the current layout (a copy of it, for a shipped one), or takes it out. */
export async function toggleStatusItem(view, cx) {
  const home = appHome(), current = String(shared("layout") ?? "main");
  const path = (name) => `${home}/layouts/${name}.json`;
  let name = current, text = await readTextFile(path(name));
  if (!text) throw new Error(`no layouts/${name}.json`);
  let doc = JSON.parse(text);
  const mine = findParent(doc, (n) => n.id === BLOCK);
  if (mine) {
    const row = mine.parent;
    row.children = row.children.filter((c) => c.id !== BLOCK);
    if (row.id === `${BLOCK}-row` && row.children.length === 1) {
      const [only] = row.children, size = row.size;
      Object.keys(row).forEach((k) => delete row[k]);
      Object.assign(row, only, { size });
    }
    await writeTextFile(path(name), JSON.stringify(doc, null, 2) + "\n", text);
    view.flash("vigie left the status bar", cx);
    return;
  }
  if (SHIPPED.includes(name) && !doc.cloned_from) {
    run("layout.clone", { name, as: `${name}-vigie` });
    name = `${name}-vigie`;
    for (let i = 0; i < 50 && !(text = await readTextFile(path(name))); i++);
    if (!text) throw new Error(`herdr didn't make layouts/${name}.json`);
    doc = JSON.parse(text);
  }
  const status = findParent(doc, (n) => n.type === "block" && n.content?.mod === "workspace-status");
  if (!status) throw new Error(`the ${name} layout has no status bar to sit beside`);
  const block = status.node, size = block.size;
  Object.keys(block).forEach((k) => delete block[k]);
  Object.assign(block, {
    id: `${BLOCK}-row`, type: "row", size,
    children: [
      { id: "status", type: "block", content: { mod: "workspace-status" } },
      { id: BLOCK, type: "block", size: { px: 240 }, content: { mod: "vigie", props: { status: true } } },
    ],
  });
  await writeTextFile(path(name), JSON.stringify(doc, null, 2) + "\n", text);
  view.flash(name === current ? "vigie is in the status bar" : `vigie is in the status bar (layout ${name}, a copy of ${current})`, cx);
}

export function alertsBody(view, tab, t) {
  const out = view.alerts, list = out?.alerts ?? [];
  const inStatus = Boolean(view.statusInLayout);
  return v_flex().id(`vigie-alerts-${tab.id}`).size_full().overflow_y_scroll().pb(16)
    .child(h_flex().min_h(44).flex_none().px(12).py(6).gap(8).items_center().border_b(1).border_color(t.border)
      .child(div().font_semibold().child("Alerts"))
      .child(div().text_size(11.5).text_color(t.dim).child(out ? (out.enabled ? `${list.length} now` : "off") : "checking…"))
      .child(div().flex_1())
      .child(view.button(`vigie-alerts-status-${tab.id}`, inStatus ? "Remove from the status bar" : "Show in the status bar", (cx) => {
        cx.spawn(async (cx) => {
          try { await toggleStatusItem(view, cx); view.statusInLayout = !inStatus; }
          catch (e) { view.flash(String(e.message ?? e), cx); }
          cx.notify();
        });
      }, { t }))
      .child(view.button(`vigie-alerts-settings-${tab.id}`, "Settings", (cx) => view.copy(view.file ?? "~/.config/vigie/vigie.toml", "the path of vigie.toml ([alerts])", cx), { t }))
      .child(view.button(`vigie-alerts-check-${tab.id}`, "↻", (cx) => { view.alertsBusy = false; checkAlerts(view, cx); }, { t })))
    .when(Boolean(out?.error), (e) => e.child(div().px(14).pt(10).text_size(12).text_color(t.ansi1).child(out.error)))
    .children(Object.entries(out?.errors ?? {}).map(([c, err], i) => div().id(`vigie-alerts-err-${i}`).px(14).pt(6).text_size(11.5).text_color(t.ansi1).child(`${c}: ${err}`)))
    .child(v_flex().pt(10).gap(2).children(list.length ? list.map((a, i) => h_flex().id(`vigie-alert-${tab.id}-${i}`).mx(6).px(8).py(5).gap(10).items_start().rounded(6).cursor_pointer()
      .hover((s) => s.bg(t.hover)).on_click((_e, cx) => view.openTarget({ cluster: a.cluster, ...a.target }, cx))
      .child(div().w(8).h(8).mt(5).rounded(4).flex_none().bg(a.level === "error" ? t.ansi1 : t.ansi3))
      .child(v_flex().flex_1().min_w(0)
        .child(h_flex().gap(8).child(div().text_size(12.5).font_semibold().truncate().child(a.title))
          .when(a.ours, (e) => e.child(div().text_size(10.5).text_color(t.accent).child("this repo")))
          .when(a.sound, (e) => e.child(div().text_size(10.5).text_color(t.dim).child("with sound"))))
        .when(Boolean(a.body), (e) => e.child(div().text_size(11.5).text_color(t.muted).truncate().child(a.body)))))
      : [div().px(14).py(4).text_size(12).text_color(out ? t.ansi2 : t.dim).child(out ? "Nothing alerting." : "Checking…")]));
}

