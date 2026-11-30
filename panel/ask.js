// Asking an agent about what you're looking at: your question, then what the agent needs (the
// cluster and its stage, the app or workload, what's wrong with it, how to look further with the
// vigie CLI). A new agent in its own tab by default; Tab picks another, or one running in this
// space. Log lines only go along from local/dev/test clusters, unless picked by hand.
import { div } from "gpui-kit";
import { h_flex, Input } from "gpui-base";
import { agents, hc, knownAgents, run } from "herdr";

function targets(view) {
  const fresh = (view.installedAgents ?? []).map((p) => ({ key: `new:${p.run.join(" ")}`, fresh: p }));
  const rank = (a) => (a.status === "idle" || a.status === "done" ? 0 : 1) * 10 + (a.focused ? 0 : 1);
  const running = agents().filter((a) => a.space === view.spaceId)
    .sort((a, b) => rank(a) - rank(b) || b.seq - a.seq)
    .map((a) => ({ key: `run:${a.address}`, agent: a }));
  return [...fresh, ...running];
}

function loadAgents(view, cx) {
  cx.spawn(async (cx) => {
    try {
      view.installedAgents = (await knownAgents()).filter((p) => p.installed && p.run?.length);
      const a = view.activeTab()?.ask;
      if (a) { a.targets = targets(view); a.at = Math.max(0, a.targets.findIndex((x) => x.key === view.askChoice)); }
    } catch { view.installedAgents ??= []; }
    cx.notify();
  });
}

export function nextTarget(view, a) {
  if (!a.targets.length) return;
  a.at = (a.at + 1) % a.targets.length;
  view.askChoice = a.targets[a.at].key;
}

export function openAsk(view, tab, cx) {
  const list = targets(view);
  if (!list.length && view.installedAgents) { view.flash("No agent found: install one (Claude Code, Codex…) or start one in a pane", cx); return; }
  tab.ask = { targets: list, at: Math.max(0, list.findIndex((x) => x.key === view.askChoice)), sending: false };
  loadAgents(view, cx);
  if ((tab.kind === "app" || tab.kind === "workload") && !tab.why) view.loadWhy(tab, cx);
  view.askInput.set_value("");
  view.askInput.focus();
  cx.notify();
}

export function closeAsk(_view, tab, cx) {
  tab.ask = null;
  cx.notify();
}

const SAFE = ["local", "dev", "test"];

function subject(tab) {
  if (tab.kind === "app") return `the Argo CD app \`${tab.name}\` (namespace ${tab.ns})`;
  if (tab.kind === "workload") return `the ${tab.wkind} \`${tab.name}\` in namespace ${tab.ns}`;
  if (tab.kind === "logs") return `the logs of ${tab.wkind}/${tab.name} in namespace ${tab.ns}`;
  if (tab.kind === "query") return `this ${tab.lang === "promql" ? "PromQL" : "log"} query`;
  return "the cluster";
}

/** The question, then what the agent needs to answer it. */
export function context(view, tab, question) {
  const c = view.cluster(tab.cluster) ?? {};
  const safe = SAFE.includes(c.stage);
  const parts = [question.trim() || "What's wrong here, and how do I fix it?", "",
    `Context from the vigie panel: ${subject(tab)}, on cluster \`${tab.cluster}\` (stage ${c.stage ?? "?"}, kubeconfig context ${c.context ?? "?"}).`];
  const why = tab.why?.report;
  if (why) {
    parts.push("", `What vigie found (${why.subject}):`, ...(why.findings.length ? why.findings.map((f) => `- ${f.level}: ${f.text}`) : ["- nothing wrong"]));
    if (why.logs?.length && safe) {
      for (const e of why.logs) parts.push("", `Last lines of ${e.pod}/${e.container}${e.previous ? " before its last restart" : ""}:`, "```", ...e.lines, "```");
    } else if (why.logs?.length) parts.push("", `(Log lines left out: ${c.stage} cluster. Read them yourself with \`vigie logs\`.)`);
  }
  if (tab.kind === "app" && tab.detail?.app) {
    const a = tab.detail.app;
    parts.push("", `Argo CD: ${a.sync} · ${a.health}; source ${a.sources?.[0] ?? "?"} ${a.path ?? ""} @ ${a.target_revision ?? "?"}, synced to ${a.revision ?? "?"}.`);
  }
  if (tab.kind === "query" && tab.inputState) parts.push("", "Query:", "```", tab.inputState.value(), "```");
  if (tab.kind === "logs" && tab.pickedLines?.length) {
    // Picked by hand: they go along whatever the stage.
    const picked = tab.pickedLines;
    parts.push("", `The log lines I picked (${picked.length}${picked.length > 300 ? ", the first 300" : ""}):`, "```", ...picked.slice(0, 300), "```");
  } else if (tab.kind === "logs" && safe && tab.lines?.length) {
    parts.push("", "Last log lines:", "```", ...tab.lines.slice(-30).map((l) => `${l.pod ?? ""} ${l.line}`), "```");
  }
  const target = tab.kind === "app" ? tab.name : tab.wkind ? `${shortKind(tab.wkind)}/${tab.name} -n ${tab.ns}` : null;
  parts.push("", `You can look yourself with the vigie CLI (\`vigie --skill\` explains it; it already knows this cluster as \`${tab.cluster}\`)` +
    (target ? `: start with \`vigie -c ${tab.cluster} why ${target}\`, then \`vigie -c ${tab.cluster} logs ${target}\`.` : "."));
  parts.push("Don't sync, restart or change anything in the cluster unless I ask.");
  return parts.join("\n");
}

export const shortKind = (k) => ({ Deployment: "deploy", StatefulSet: "sts", DaemonSet: "ds", CronJob: "cj" })[k] ?? k;

export function sendAsk(view, tab, cx) {
  const a = tab.ask, target = a?.targets[a.at];
  if (!target || a.sending) return;
  const text = context(view, tab, view.askInput.value());
  view.askChoice = target.key;
  if (target.fresh) {
    run("tab.new", { name: `Ask · ${tab.title}`, folder: view.folder(), argv: target.fresh.run, task: text, focus: true });
    tab.ask = null;
    view.flash(`Asked a new ${target.fresh.name} in its own tab`, cx);
    cx.notify();
    return;
  }
  const agent = target.agent;
  a.sending = true;
  cx.spawn(async (cx) => {
    try {
      const r = await hc(["send", agent.address, text]);
      if (r.code !== 0) throw new Error(r.stderr.trim() || `hc send exited with ${r.code}`);
      tab.ask = null;
      run("agent.focus", { terminal: agent.address });
      view.flash(`Sent to ${agent.app ?? agent.title} (${agent.address})`, cx);
    } catch (e) { a.sending = false; view.flash(String(e.message ?? e), cx); }
    cx.notify();
  });
  cx.notify();
}

function targetName(target) {
  if (!target) return "looking for agents…";
  if (target.fresh) return `new ${target.fresh.name} tab`;
  const g = target.agent;
  return `${g.app ?? g.title ?? "agent"} · ${g.tab_name ?? g.address}${g.status ? ` · ${g.status}` : ""}`;
}

function about(view, tab) {
  const n = tab.kind === "logs" ? tab.picked?.size ?? 0 : 0;
  if (!n) return `about ${tab.title}`;
  const stage = view.cluster(tab.cluster)?.stage;
  return `about ${n} picked entr${n === 1 ? "y" : "ies"}${SAFE.includes(stage) ? "" : ` (they go along, on ${stage ?? "this cluster"})`}`;
}

export function askBar(view, tab, t) {
  const a = tab.ask, name = targetName(a.targets[a.at]);
  return h_flex().h(40).flex_none().px(10).gap(8).items_center().bg(t.raised).border_b(1).border_color(t.border).key_context("VigieAsk")
    .child(div().text_size(12).text_color(t.muted).child("Ask"))
    .child(div().id(`vigie-ask-agent-${tab.id}`).px(8).py(2).rounded(5).text_size(12).text_color(t.accent).cursor_pointer().hover((s) => s.bg(t.hover))
      .on_click((_e, cx) => { nextTarget(view, a); cx.notify(); })
      .child(a.targets.length > 1 ? `${name} ▾` : name))
    .child(div().text_size(12).text_color(t.muted).child(about(view, tab)))
    .child(h_flex().h(28).flex_1().min_w(120).px(8).items_center().rounded(6).border_1().border_color(t.accent).bg(t.background)
      .child(Input.new(view.askInput).flex_1().h_full().text_size(12)))
    .child(div().text_size(11).text_color(t.dim).child(a.sending ? "sending…" : "Enter · Tab another agent · Esc"));
}
