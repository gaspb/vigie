// Asking an agent about what you're looking at: your question, then what goes along, in parts you
// can see and switch off (what vigie found, log lines, a screenshot of the panel, how to look
// further with the vigie CLI). A new agent in the space of the repo behind it, or here, or one
// already running. Log lines only go along from local/dev/test clusters, unless picked by hand
// or switched on.
import { div, image } from "gpui-kit";
import { v_flex, h_flex, Textarea } from "gpui-base";
import { agents, hc, knownAgents, run, spaces, exec, appHome, shared, setShared, pickFiles } from "herdr";
import { call } from "./api.js";
import { copyable } from "./views.js";

/**
 * New agents in each space that has the repo behind what's asked about (its code, then its
 * manifests), then here; then agents running there and here.
 */
function targets(view, homes = []) {
  const installed = view.installedAgents ?? [];
  const places = [...homes, ...(homes.some((h) => h.space.id === view.spaceId) ? [] : [null])];
  const fresh = places.flatMap((home) => installed.map((p) => ({ key: `new:${home?.space.id ?? "here"}:${p.run.join(" ")}`, fresh: p, home })));
  const ids = new Set([view.spaceId, ...homes.map((h) => h.space.id)]);
  const rank = (a) => (a.space === homes[0]?.space.id ? 0 : 100) + (a.status === "idle" || a.status === "done" ? 0 : 1) * 10 + (a.focused ? 0 : 1);
  const running = agents().filter((a) => ids.has(a.space))
    .sort((a, b) => rank(a) - rank(b) || b.seq - a.seq)
    .map((a) => ({ key: `run:${a.address}`, agent: a }));
  return [...fresh, ...running];
}

/** What to look the repo up by: an app, a workload, or what an alert's labels name. */
function lookup(view, tab) {
  if (tab.kind === "app") return { app: `${tab.ns}/${tab.name}` };
  const w = tab.kind === "alert" ? view.labeled(tab.cluster, tab.instances?.[0]?.labels ?? {}) : { kind: tab.wkind, ns: tab.ns, name: tab.name };
  return w?.kind && w.kind !== "Pod" ? { kind: w.kind, ns: w.ns, name: w.name } : null;
}

/** The space whose folder holds the repo that deploys it; null for this one or none. */
function findHome(view, tab, cx) {
  const what = lookup(view, tab);
  const local = spaces().filter((s) => !s.machine && s.folder);
  if (!what || !local.length) return;
  cx.spawn(async (cx) => {
    try {
      const out = await call("POST", `/clusters/${encodeURIComponent(tab.cluster)}/homes`, { folders: local.map((s) => s.folder), ...what });
      const a = tab.ask;
      if (!a) return;
      a.homes = uniqueHomes([...out.homes.flatMap((h) => {
        const space = local.find((s) => s.folder === h.folder && s.id === view.spaceId) ?? local.find((s) => s.folder === h.folder);
        return space ? [{ space, folder: h.folder, repo: h.repo, why: h.why }] : [];
      }), ...draftHomes()]);
      a.missing = !a.homes.length && out.sources[0] ? out.sources[0].replace(/^https?:\/\/|^git@|\.git$/g, "").replace(":", "/") : null;
      a.targets = targets(view, a.homes);
      a.at = Math.max(0, a.targets.findIndex((x) => x.key === view.askChoice));
    } catch {}
    cx.notify();
  });
}

function loadAgents(view, cx) {
  cx.spawn(async (cx) => {
    try {
      view.installedAgents = (await knownAgents()).filter((p) => p.installed && p.run?.length);
      const a = view.activeTab()?.ask;
      if (a) { a.targets = targets(view, a.homes); a.at = Math.max(0, a.targets.findIndex((x) => x.key === view.askChoice)); }
    } catch { view.installedAgents ??= []; }
    cx.notify();
  });
}

export function nextTarget(view, a) {
  if (!a.targets.length) return;
  a.at = (a.at + 1) % a.targets.length;
  view.askChoice = a.targets[a.at].key;
}

const SHOTS = "data/vigie-shots";

/** The panel as it looks now, before the composer covers it: a file the agent can open. */
async function screenshot() {
  const dir = `${appHome()}/${SHOTS}`, name = `ask-${Date.now()}.png`;
  await exec("sh", ["-c", `mkdir -p '${dir}' && ls -t '${dir}'/*.png 2>/dev/null | tail -n +20 | xargs rm -f`]);
  const r = await exec("herdr-app", ["shot", `${dir}/${name}`], { timeout: 8000 });
  return r.code === 0 ? { path: `${dir}/${name}`, rel: `${SHOTS}/${name}` } : null;
}

const IMAGE = /\.(png|jpe?g|gif|webp|bmp)$/i;
const q = (p) => `'${p.replace(/'/g, "'\\''")}'`;

/** An image is copied next to the screenshots (for its thumbnail); other files go as they are. */
async function keepFile(path) {
  const name = path.split("/").pop();
  if (!IMAGE.test(name)) return { path, name };
  const dir = `${appHome()}/${SHOTS}`, kept = `ask-${Date.now()}-${name.replace(/[^\w.-]/g, "_")}`;
  const r = await exec("sh", ["-c", `mkdir -p ${q(dir)} && cp ${q(path)} ${q(`${dir}/${kept}`)}`]);
  return r.code === 0 ? { path, name, rel: `${SHOTS}/${kept}` } : { path, name };
}

/** The clipboard's image saved as a file (wl-paste, xclip or macOS), or null when it holds none. */
async function clipboardImage() {
  const dir = `${appHome()}/${SHOTS}`, name = `paste-${Date.now()}.png`, f = `${dir}/${name}`;
  const script = `mkdir -p ${q(dir)}; f=${q(f)}
if command -v wl-paste >/dev/null 2>&1 && t=$(wl-paste --list-types 2>/dev/null | grep -m1 '^image/'); then wl-paste --type "$t" > "$f" 2>/dev/null
elif command -v xclip >/dev/null 2>&1 && t=$(xclip -selection clipboard -t TARGETS -o 2>/dev/null | grep -m1 '^image/'); then xclip -selection clipboard -t "$t" -o > "$f" 2>/dev/null
elif command -v osascript >/dev/null 2>&1; then osascript -e "set f to open for access POSIX file \"$f\" with write permission" -e 'write (the clipboard as «class PNGf») to f' -e 'close access f' >/dev/null 2>&1
fi
[ -s "$f" ] && echo ok || rm -f "$f"`;
  const r = await exec("sh", ["-c", script], { timeout: 5000 });
  return r.stdout?.includes("ok") ? { path: f, name: "pasted image", rel: `${SHOTS}/${name}` } : null;
}

/** Files to go along: picked, dropped or pasted. */
function addFiles(view, tab, paths, cx) {
  const a = tab.ask;
  if (!a) return;
  cx.spawn(async (cx) => {
    for (const p of paths) if (!a.files.some((f) => f.path === p)) a.files.push(await keepFile(p));
    cx.notify();
  });
}

function pasteImage(view, tab, cx, quiet) {
  const a = tab.ask;
  if (!a) return;
  cx.spawn(async (cx) => {
    const img = await clipboardImage().catch(() => null);
    if (img) a.files.push(img);
    else if (!quiet) view.flash("No image in the clipboard (needs wl-paste, xclip or macOS)", cx);
    cx.notify();
  });
}

const filesPart = (tab) => (tab.ask?.files?.length
  ? [{ id: "files", label: `Files (${tab.ask.files.length})`, on: true,
    text: ["Files I attached (open them):", ...tab.ask.files.map((f) => `- ${f.path}`)].join("\n") }]
  : []);

const DRAFT = "vigie.ask.draft";

/** What was attached from other views, kept until sent or cleared: `{question, items: [{key, title, text, shot, homes}]}`. */
export function draft() {
  return shared(DRAFT) ?? null;
}

function saveDraft(d) {
  setShared(DRAFT, d?.items?.length ? d : null);
}

export function clearDraft(cx) {
  saveDraft(null);
  cx.notify();
}

function dropItem(key, cx) {
  const d = draft();
  if (d) saveDraft({ ...d, items: d.items.filter((x) => x.key !== key) });
  cx.notify();
}

const tabKey = (tab) => `${tab.cluster}:${tab.kind}:${tab.title}`;

/** Puts what goes along from this view aside, to ask about with what's attached elsewhere. */
export function attach(view, tab, cx) {
  const a = tab.ask;
  const parts = contextParts(view, tab).filter((p) => isOn(a, p) && !["how", "repo"].includes(p.id));
  const d = draft() ?? { items: [] };
  const key = tabKey(tab);
  const item = { key, title: tab.cluster ? `${tab.title} · ${tab.cluster}` : tab.title, text: parts.map((p) => p.text).join("\n\n"),
    shot: parts.some((p) => p.id === "shot") ? a.shot : null,
    homes: a.homes.map((h) => ({ space: h.space.id, folder: h.folder, repo: h.repo, why: h.why })) };
  saveDraft({ question: view.askInput.value(), items: [...d.items.filter((x) => x.key !== key), item] });
  tab.ask = null;
  view.flash(`Attached ${tab.title}: ask from any view`, cx);
  cx.notify();
}

/** The places attached views' repos are in, as targets want them. */
function draftHomes() {
  const all = spaces();
  return (draft()?.items ?? []).flatMap((x) => x.homes ?? []).flatMap((h) => {
    const space = all.find((s) => s.id === h.space);
    return space ? [{ ...h, space }] : [];
  });
}

const uniqueHomes = (homes) => homes.filter((h, i, all) => all.findIndex((x) => x.space.id === h.space.id) === i);

export function openAsk(view, tab, cx) {
  const list = targets(view);
  if (!list.length && view.installedAgents) { view.flash("No agent found: install one (Claude Code, Codex…) or start one in a pane", cx); return; }
  if ((tab.kind === "app" || tab.kind === "workload") && !tab.why) view.loadWhy(tab, cx);
  cx.spawn(async (cx) => {
    const shot = await screenshot().catch(() => null);
    const homes = draftHomes();
    tab.ask = { targets: targets(view, homes), at: 0, sending: false, homes, flip: new Set(), preview: false, shot, files: [] };
    tab.ask.at = Math.max(0, tab.ask.targets.findIndex((x) => x.key === view.askChoice));
    loadAgents(view, cx);
    findHome(view, tab, cx);
    view.askInput.set_value(draft()?.question ?? "");
    view.askInput.focus();
    cx.notify();
  });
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
  if (tab.kind === "alert") return `the Prometheus alert \`${tab.alertname}\`${tab.ns ? ` in namespace ${tab.ns}` : ""}`;
  if (tab.kind === "deploy" && tab.askFollow) return `my commit's way to the Argo CD app \`${tab.askFollow.app}\``;
  if (tab.kind === "dashboard") return `the Grafana dashboard \`${tab.title}\``;
  return "the cluster";
}

const block = (title, lines) => [title, "```", ...lines, "```"].join("\n");

/**
 * What goes along, in parts: `{id, label, text, on, fixed?, why?}`. `on` is the default: log
 * lines and pod output stay out on clusters that aren't local/dev/test (`why` says so).
 */
export function contextParts(view, tab) {
  if (!tab.cluster) return [...(tab.ask?.shot ? [{ id: "shot", label: "Screenshot", on: true, text: `A screenshot of what I'm looking at in the vigie panel: ${tab.ask.shot.path}` }] : []), ...filesPart(tab)];
  const c = view.cluster(tab.cluster) ?? {};
  const safe = SAFE.includes(c.stage);
  const notSafe = safe ? null : `${c.stage ?? "this"} cluster`;
  const out = [{ id: "where", fixed: true, on: true, label: "Where",
    text: `Context from the vigie panel: ${subject(tab)}, on cluster \`${tab.cluster}\` (stage ${c.stage ?? "?"}, kubeconfig context ${c.context ?? "?"}).` }];
  const why = tab.why?.report;
  if (why) {
    out.push({ id: "found", label: "What vigie found", on: true,
      text: [`What vigie found (${why.subject}):`, ...(why.findings.length ? why.findings.map((f) => `- ${f.level}: ${f.text}`) : ["- nothing wrong"])].join("\n") });
    if (why.logs?.length) {
      out.push({ id: "crash", label: `Last lines (${why.logs.length} container${why.logs.length === 1 ? "" : "s"})`, on: safe, why: notSafe,
        text: why.logs.map((e) => block(`Last lines of ${e.pod}/${e.container}${e.previous ? " before its last restart" : ""}:`, e.lines)).join("\n\n") });
    }
  }
  if (tab.kind === "app" && tab.detail?.app) {
    const a = tab.detail.app;
    out.push({ id: "argo", label: "Argo CD status", on: true,
      text: `Argo CD: ${a.sync} · ${a.health}; source ${a.sources?.[0] ?? "?"} ${a.path ?? ""} @ ${a.target_revision ?? "?"}, synced to ${a.revision ?? "?"}.` });
  }
  if (tab.kind === "alert" && tab.instances?.length) {
    out.push({ id: "alert", label: `Firing (${tab.instances.length})`, on: true, text: tab.instances.slice(0, 5).map((x) => {
      const l = x.labels ?? {}, an = x.annotations ?? {};
      return [`Firing since ${x.active_at ?? "?"}${x.value ? `, value ${x.value}` : ""}: ${an.summary ?? an.description ?? ""}`,
        `Labels: ${Object.entries(l).map(([k, v]) => `${k}=${v}`).join(", ")}`, an.runbook_url ? `Runbook: ${an.runbook_url}` : ""].filter(Boolean).join("\n");
    }).join("\n\n") });
  }
  const d = tab.kind === "deploy" && tab.askFollow && view.deploys;
  if (d) {
    const f = tab.askFollow;
    out.push({ id: "deploy", label: "Its steps", on: true, text: [`Commit ${d.commit.short} "${d.commit.subject}" (this repo), followed by \`vigie watch\`:`,
      ...f.steps.filter((s) => s.state !== "skipped").map((s) => `- ${s.name}: ${s.state}${s.detail ? ` (${s.detail})` : ""}`)].join("\n") });
    if (f.evidence.length) out.push({ id: "evidence", label: "Pod output", on: safe, why: notSafe, text: block("What vigie saw:", f.evidence) });
  }
  if (tab.kind === "query" && tab.inputState) out.push({ id: "query", label: "The query", on: true, text: block("Query:", [tab.inputState.value()]) });
  if (tab.kind === "logs" && tab.pickedLines?.length) {
    const picked = tab.pickedLines;
    out.push({ id: "picked", label: `Picked lines (${picked.length})`, on: true,
      text: block(`The log lines I picked (${picked.length}${picked.length > 300 ? ", the first 300" : ""}):`, picked.slice(0, 300)) });
  } else if (tab.kind === "logs" && tab.lines?.length) {
    out.push({ id: "lines", label: "Last 30 lines", on: safe, why: notSafe, text: block("Last log lines:", tab.lines.slice(-30).map((l) => `${l.pod ?? ""} ${l.line}`)) });
  }
  const home = tab.ask?.targets[tab.ask.at]?.home;
  if (home) out.push({ id: "repo", fixed: true, on: true, label: "Its repo", text: home.why === "source" ? `You're in the repo with its manifests (${home.repo}).` : `You're in its repo (${home.repo}).` });
  if (tab.ask?.shot) out.push({ id: "shot", label: "Screenshot", on: true, text: `A screenshot of what I'm looking at in the vigie panel: ${tab.ask.shot.path}` });
  out.push(...filesPart(tab));
  const w = tab.kind === "alert" ? view.labeled(tab.cluster, tab.instances?.[0]?.labels ?? {}) : null;
  const target = tab.kind === "app" ? tab.name : tab.kind === "deploy" && tab.askFollow ? tab.askFollow.app
    : tab.wkind ? `${shortKind(tab.wkind)}/${tab.name} -n ${tab.ns}` : w?.kind ? `${shortKind(w.kind)}/${w.name} -n ${w.ns}` : null;
  out.push({ id: "how", fixed: true, on: true, label: "How to look further",
    text: `You can look yourself with the vigie CLI (\`vigie --skill\` explains it; it already knows this cluster as \`${tab.cluster}\`)` +
      (target ? `: start with \`vigie -c ${tab.cluster} why ${target}\`, then \`vigie -c ${tab.cluster} logs ${target}\`.` : ".") +
      "\nDon't sync, restart or change anything in the cluster unless I ask." });
  return out;
}

const isOn = (a, p) => p.fixed || (a?.flip.has(p.id) ? !p.on : p.on);

/** The question, then what goes along. */
export function context(view, tab, question) {
  const items = (draft()?.items ?? []).filter((x) => x.key !== tabKey(tab));
  const parts = contextParts(view, tab).filter((p) => isOn(tab.ask, p));
  return [question.trim() || "What's wrong here, and how do I fix it?",
    ...items.map((x) => `From ${x.title}:\n${x.text}`),
    ...(items.length && parts.length ? [`And from ${tab.title}${tab.cluster ? ` · ${tab.cluster}` : ""}, where I am now:`] : []),
    ...parts.map((p) => p.text)].join("\n\n");
}

export const shortKind = (k) => ({ Deployment: "deploy", StatefulSet: "sts", DaemonSet: "ds", CronJob: "cj" })[k] ?? k;

export function sendAsk(view, tab, cx) {
  const a = tab.ask, target = a?.targets[a.at];
  if (!target || a.sending) return;
  const text = context(view, tab, view.askInput.value());
  view.askChoice = target.key;
  if (target.fresh) {
    const home = target.home;
    run("tab.new", { name: `Ask · ${tab.title}`, ...(home ? { space: home.space.id } : {}), folder: home?.folder ?? view.folder(), argv: target.fresh.run, task: text, focus: true });
    tab.ask = null;
    saveDraft(null);
    view.flash(home ? `Asked a new ${target.fresh.name} in ${home.space.name}` : `Asked a new ${target.fresh.name} in its own tab`, cx);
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
      saveDraft(null);
      run("agent.focus", { terminal: agent.address });
      view.flash(`Sent to ${agent.app ?? agent.title} (${agent.address})`, cx);
    } catch (e) { a.sending = false; view.flash(String(e.message ?? e), cx); }
    cx.notify();
  });
  cx.notify();
}

function targetName(target) {
  const home = target.home;
  if (target.fresh) return home ? `New ${target.fresh.name} in ${home.space.name}${home.why === "source" ? " (manifests)" : ""}` : `New ${target.fresh.name} here`;
  const g = target.agent;
  return `${g.app ?? g.title ?? "agent"} · ${g.tab_name ?? g.address}${g.status ? ` · ${g.status}` : ""}`;
}

function about(view, tab) {
  const n = tab.kind === "logs" ? tab.picked?.size ?? 0 : 0;
  return n ? `about ${n} picked entr${n === 1 ? "y" : "ies"}` : `about ${tab.title}`;
}

const pill = (id, t, text, on, onClick, color) => div().id(id).px(8).py(3).rounded(6).text_size(11.5).cursor_pointer()
  .bg(on ? t.selected : t.background).border_1().border_color(on ? (color ?? t.accent) : t.border)
  .text_color(on ? t.foreground : t.dim).hover((s) => s.opacity(0.85)).on_click((_e, cx) => onClick(cx)).child(text);

/** The composer: question, where it goes, what goes along (each part on or off, all of it to read). */
export function askBar(view, tab, t) {
  const a = tab.ask, parts = contextParts(view, tab), font = view.font();
  const label = (text) => div().w(44).flex_none().pt(4).text_size(11).text_color(t.dim).child(text);
  const send = (cx) => sendAsk(view, tab, cx);
  return v_flex().flex_none().px(12).py(10).gap(8).bg(t.raised).border_b(1).border_color(t.border).key_context("VigieAsk")
    .on_drop((e, cx) => addFiles(view, tab, e.paths ?? [], cx))
    .on_key_down((e, cx) => {
      if (["cmd-enter", "ctrl-enter", "secondary-enter"].includes(e.keystroke)) { send(cx); cx.stop_propagation(); }
      // The text pastes as usual; an image in the clipboard goes along too.
      else if (["ctrl-v", "cmd-v", "secondary-v"].includes(e.keystroke)) pasteImage(view, tab, cx, true);
      else if (e.keystroke === "escape") { closeAsk(view, tab, cx); cx.stop_propagation(); }
    })
    .child(h_flex().gap(8).items_center()
      .child(div().text_size(12.5).font_semibold().child("Ask an agent"))
      .child(div().flex_1().min_w(0).truncate().text_size(12).text_color(t.muted).child(about(view, tab)))
      .child(div().text_size(11).text_color(t.dim).child(a.sending ? "sending…" : "Ctrl+Enter to send · Esc")))
    .child(div().rounded(6).border_1().border_color(t.accent).bg(t.background).px(8).py(4)
      .child(Textarea.new(view.askInput).w_full().text_size(12.5)))
    .child(h_flex().gap(6).items_start()
      .child(label("To"))
      .child(h_flex().flex_1().gap(6).flex_wrap().children(a.targets.length
        ? a.targets.map((x, i) => pill(`vigie-ask-to-${tab.id}-${i}`, t, targetName(x), i === a.at, (cx) => { a.at = i; view.askChoice = x.key; cx.notify(); }))
        : [div().text_size(11.5).text_color(t.dim).child("looking for agents…")]))
      .when(Boolean(a.missing), (e) => e.child(div().pt(4).text_size(11).text_color(t.dim).child(`no space has ${a.missing} open`))))
    .child(h_flex().gap(6).items_start()
      .child(label("With"))
      .child(h_flex().flex_1().gap(6).flex_wrap()
        .children((draft()?.items ?? []).filter((x) => x.key !== tabKey(tab)).map((x, i) => h_flex().id(`vigie-ask-att-${tab.id}-${i}`).gap(6).px(8).py(3).rounded(6)
          .text_size(11.5).bg(t.selected).border_1().border_color(t.accent)
          .child(div().child(`📎 ${x.title}`))
          .child(div().id(`vigie-ask-att-x-${tab.id}-${i}`).text_color(t.dim).cursor_pointer().hover((s) => s.text_color(t.ansi1)).on_click((_e, cx) => dropItem(x.key, cx)).child("×"))))
        .children(parts.filter((p) => !p.fixed).map((p) => {
        const on = isOn(a, p);
        return pill(`vigie-ask-part-${tab.id}-${p.id}`, t, `${on ? "✓" : "○"} ${p.label}${!on && p.why ? ` · off: ${p.why}` : ""}`, on,
          (cx) => { if (a.flip.has(p.id)) a.flip.delete(p.id); else a.flip.add(p.id); cx.notify(); });
      })))
      .when(Boolean(a.shot) && isOn(a, { id: "shot", on: true }), (e) => e.child(div().w(120).h(72).flex_none().rounded(4).overflow_hidden().border_1().border_color(t.border)
        .child(image(a.shot.rel).size_full()))))
    .child(h_flex().gap(6).items_start()
      .child(label("Files"))
      .child(h_flex().flex_1().gap(6).flex_wrap().items_center()
        .children(a.files.map((f, i) => h_flex().id(`vigie-ask-file-${tab.id}-${i}`).gap(6).px(6).py(3).rounded(6).text_size(11.5)
          .bg(t.selected).border_1().border_color(t.accent)
          .when(Boolean(f.rel), (e) => e.child(div().w(40).h(26).flex_none().rounded(3).overflow_hidden().child(image(f.rel).size_full())))
          .child(div().max_w(220).truncate().child(f.rel ? f.name : `📄 ${f.name}`))
          .child(div().id(`vigie-ask-file-x-${tab.id}-${i}`).text_color(t.dim).cursor_pointer().hover((s) => s.text_color(t.ansi1))
            .on_click((_e, cx) => { a.files.splice(i, 1); cx.notify(); }).child("×"))))
        .child(view.button(`vigie-ask-pick-${tab.id}`, "Attach file…", (cx) => {
          cx.spawn(async (cx) => {
            const picked = await pickFiles({ prompt: "Attach", multiple: true }).catch(() => null);
            if (picked?.length) addFiles(view, tab, picked, cx);
          });
        }, { t }))
        .child(view.button(`vigie-ask-paste-${tab.id}`, "Paste image", (cx) => pasteImage(view, tab, cx, false), { t }))
        .child(div().text_size(11).text_color(t.dim).child("or drop files here, or Ctrl+V an image"))))
    .when(a.preview, (e) => e.child(v_flex().id(`vigie-ask-preview-${tab.id}`).max_h(260).overflow_y_scroll().p(8).rounded(6).bg(t.background)
      .border_1().border_color(t.border).font_family(font.font_family).text_size(11)
      .child(copyable(`vigie-ask-text-${tab.id}`, context(view, tab, view.askInput.value())))))
    .child(h_flex().gap(6).items_center()
      .child(view.button(`vigie-ask-send-${tab.id}`, "Send", send, { t, primary: true, disabled: !a.targets.length }))
      .child(view.button(`vigie-ask-preview-btn-${tab.id}`, a.preview ? "Hide what goes along" : "Show what goes along", (cx) => { a.preview = !a.preview; cx.notify(); }, { t }))
      .when(Boolean(tab.cluster), (e) => e.child(view.button(`vigie-ask-attach-${tab.id}`, "Attach and keep looking", (cx) => attach(view, tab, cx), { t })))
      .child(view.button(`vigie-ask-copy-${tab.id}`, "Copy", (cx) => view.copy(context(view, tab, view.askInput.value()), "the question and its context", cx), { t }))
      .child(div().flex_1())
      .child(view.button(`vigie-ask-cancel-${tab.id}`, "Cancel", (cx) => closeAsk(view, tab, cx), { t })));
}
