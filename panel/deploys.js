// The repo's last commit on its way to the clusters: checked every 15 s while it's on its way, every
// minute once it's there (a new commit shows up then). Its end, live or failed, posts a toast;
// copies of the panel share what they've told.
import { div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { notify, shared, setShared } from "herdr";
import { call } from "./api.js";
import { copyable, bars } from "./views.js";

const TOLD = "vigie.deploys";
const FINISHED = ["done", "failed", "unknown"];

export function stateColor(t, s) {
  return { done: t.ansi2, failed: t.ansi1, running: t.ansi4, waiting: t.dim, unknown: t.dim, skipped: t.dim }[s] ?? t.dim;
}

const MARK = { done: "✓", running: "~", waiting: "·", failed: "✗", unknown: "?", skipped: "–" };

/** Where it is in a few words: live, failed, or the step it's at. */
export function shortState(f) {
  if (f.state === "done") return "live";
  if (f.state === "failed") return "failed";
  if (f.state === "unknown") return "can't tell";
  const at = f.steps.find((s) => s.state === "running" || s.state === "waiting");
  return { pushed: "not pushed", built: "building", deployed: "deploying", "rolled out": "rolling out", settled: "settling" }[at?.name] ?? f.state;
}

/** The worst of a cluster's apps: failed, on its way, can't tell, live. */
export function worst(follows) {
  const rank = { failed: 0, running: 1, waiting: 2, unknown: 3, done: 4 };
  return [...follows].sort((a, b) => (rank[a.state] ?? 5) - (rank[b.state] ?? 5))[0];
}

export function loadDeploys(view, cx, force = false) {
  const dir = view.folder();
  if (!dir || view.deploysBusy) return;
  const d = view.deploys;
  const unfinished = d?.follows?.some((f) => !FINISHED.includes(f.state));
  if (!force && d && !unfinished && Date.now() - (view.deploysAt ?? 0) < 60000) return;
  view.deploysBusy = true;
  view.deploysAt = Date.now();
  cx.spawn(async (cx) => {
    try {
      const out = await call("GET", `/deploys?cwd=${encodeURIComponent(dir)}`);
      view.deploys = out;
      for (const tab of view.tabs.filter((x) => x.kind === "deploy")) tab.title = `deploy · ${out.commit.short}`;
      tell(out);
    } catch (e) {
      view.deploys = { error: String(e.message ?? e), follows: [] };
    } finally {
      view.deploysBusy = false;
      cx.notify();
    }
  });
}

function tell(out) {
  const before = shared(TOLD) ?? {};
  const now = {};
  for (const f of out.follows) {
    const key = `${out.commit.sha}:${f.cluster}/${f.app}`;
    now[key] = f.state;
    const was = before[key];
    if (!was || FINISHED.includes(was) || !FINISHED.includes(f.state) || f.state === "unknown") continue;
    const action = { name: "tab.new", args: { mod: "vigie", name: "Clusters", props: { open: { kind: "deploy", cluster: f.cluster } } } };
    if (f.state === "done") notify({ title: `${out.commit.short} is live on ${f.cluster}/${f.app}`, body: out.commit.subject, level: "success", action });
    else notify({ title: `${out.commit.short} failed on ${f.cluster}/${f.app}`, body: f.evidence[0] ?? f.steps.find((s) => s.state === "failed")?.detail ?? "", level: "error", action });
  }
  setShared(TOLD, now);
}

export function deployBody(view, tab, t) {
  const d = view.deploys, font = view.font();
  if (!d) return div().px(14).py(10).text_size(12).text_color(t.dim).child("Checking…");
  if (d.error) return div().px(14).py(10).text_size(12).text_color(t.ansi1).child(d.error);
  const follows = [...d.follows].sort((a, b) => (b.cluster === tab.cluster) - (a.cluster === tab.cluster));
  const card = (f, i) => {
    const id = `vigie-deploy-${tab.id}-${i}`;
    const [kind, ns, name] = (f.workloads[0] ?? "").split("/");
    const said = f.steps.filter((s) => s.state === "failed").map((s) => s.detail).join("\n");
    const evidence = f.evidence.filter((x) => !said.includes(x));
    return v_flex().mx(10).mt(10).p(10).gap(4).rounded(8).border_1().border_color(f.state === "failed" ? t.ansi1 : t.border)
      .child(h_flex().gap(8).items_center().pb(4)
        .child(div().font_semibold().child(`${f.cluster}/${f.app}`))
        .child(div().text_size(11).text_color(t.dim).child(`by ${f.by}`))
        .child(div().flex_1())
        .child(div().text_size(12).text_color(stateColor(t, f.state)).child(shortState(f))))
      .children(f.steps.filter((s) => s.state !== "skipped").map((s) => h_flex().gap(8).items_start().text_size(12)
        .child(div().w(12).flex_none().text_color(stateColor(t, s.state)).child(MARK[s.state] ?? "·"))
        .child(div().w(76).flex_none().text_color(s.state === "waiting" ? t.dim : t.foreground).child(s.name))
        .child(div().flex_1().min_w(0).text_color(s.state === "failed" ? t.ansi1 : t.muted).child(s.detail))))
      .when(evidence.length > 0, (e) => e.child(v_flex().mt(4).p(8).rounded(6).bg(t.raised).font_family(font.font_family).text_size(11)
        .child(copyable(`${id}-ev`, evidence.join("\n")))))
      .child(h_flex().gap(6).pt(4)
        .child(view.button(`${id}-app`, "App", (cx) => view.openApp(f.cluster, f.namespace, f.app, cx), { t }))
        .when(f.state !== "done", (e) => e.child(view.button(`${id}-ask`, "Ask agent", (cx) => { tab.askFollow = f; tab.cluster = f.cluster; view.ask(tab, cx); }, { t, primary: true })))
        .when(Boolean(name), (e) => e.child(view.button(`${id}-logs`, "Logs", (cx) => view.openLogs(f.cluster, kind, ns, name, null, cx), { t })))
        .when(f.evidence.length > 0, (e) => e.child(view.button(`${id}-copy`, "Copy", (cx) => view.copy(f.evidence.join("\n"), "what went wrong", cx), { t }))));
  };
  return v_flex().size_full().min_h(0)
    .child(bars(view, tab, t))
    .child(h_flex().min_h(44).flex_none().px(12).py(6).gap(8).items_center().border_b(1).border_color(t.border)
      .child(div().font_family(font.font_family).text_color(t.accent).child(d.commit.short))
      .child(div().flex_1().min_w(0).truncate().child(d.commit.subject))
      .when(d.not_followed?.length > 0, (e) => e.child(div().text_size(11).text_color(t.dim).child(`not on ${d.not_followed.join(", ")} (prod)`)))
      .child(view.button(`vigie-deploy-refresh-${tab.id}`, "↻", (cx) => loadDeploys(view, cx, true), { t })))
    .child(v_flex().id(`vigie-deploy-${tab.id}`).flex_1().min_h(0).overflow_y_scroll().pb(14)
      .children(Object.entries(d.errors ?? {}).map(([c, err], i) => div().id(`vigie-deploy-err-${i}`).px(14).pt(8).text_size(11.5).text_color(t.ansi1).child(`${c}: ${err}`)))
      .children(follows.length ? follows.map(card) : [div().px(14).py(10).text_size(12).text_color(t.dim).child("No Argo CD app deploys this repo.")]));
}
