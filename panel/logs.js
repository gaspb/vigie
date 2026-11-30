// Logs, read like a log viewer: each entry's time, level, message and fields, a stack trace folded
// under its entry. Pick one or several (click, ⌘/Ctrl-click, Shift-click) to see them whole, copy
// them or ask an agent about them.
import { div } from "gpui-kit";
import { v_flex, h_flex, Input, Scrollbar, v_virtual_list } from "gpui-base";
import { tint, clock } from "./chart.js";
import { bars, toolbar, seg, errorBox, dimText, copyable, SINCE } from "./views.js";

const ROW = 24;
const LEVELS = {
  trace: "trace", trc: "trace", debug: "debug", dbg: "debug", info: "info", inf: "info", notice: "info",
  warn: "warn", warning: "warn", wrn: "warn", error: "error", err: "error", fatal: "error", panic: "error",
  crit: "error", critical: "error", alert: "error", emerg: "error",
};
const levelOf = (s) => (s == null ? null : LEVELS[String(s).toLowerCase()] ?? null);

const DATE = /^\[?(\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:[.,]\d+)?(?:Z|[+-]\d\d:?\d\d)?)\]?\s*/;
const HEAD_LEVEL = /^\[?(TRACE|DEBUG|INFO|NOTICE|WARN|WARNING|ERROR|FATAL|PANIC|CRITICAL)\]?:?\s+/i;
// A Rust module path with its line (`meteroid_rest::auth:447`), where the message starts.
const TARGET = /(?:^|\s)((?:[A-Za-z_]\w*::)+\w+(?::\d+)?):\s/;
// A line that goes on the entry above it: a stack trace, an error report, an indented line.
const CONTINUES = /^(\s|[│├└╰╭┬─▶|]|at\s|Caused by|Traceback|File "|\.\.\. \d+ more)/;

const unquote = (v) => { try { return JSON.parse(v); } catch { return v.slice(1, -1); } };

/** `message key=value key="a value"` into the message and its fields (values may hold spaces). */
export function splitFields(s) {
  const start = s.search(/(?:^|\s)[A-Za-z_][\w.\-]*=/);
  if (start < 0) return [s, []];
  let rest = s.slice(start).trimStart();
  const fields = [];
  while (rest) {
    const k = /^([A-Za-z_][\w.\-]*)=/.exec(rest);
    if (!k) { if (fields.length) fields[fields.length - 1][1] += ` ${rest}`; break; }
    rest = rest.slice(k[0].length);
    let v;
    const q = rest.startsWith('"') && /^"(?:[^"\\]|\\.)*"/.exec(rest);
    if (q) { v = String(unquote(q[0])); rest = rest.slice(q[0].length).trimStart(); }
    else {
      const next = rest.search(/\s[A-Za-z_][\w.\-]*=/);
      v = next < 0 ? rest : rest.slice(0, next);
      rest = next < 0 ? "" : rest.slice(next).trimStart();
    }
    fields.push([k[1], v]);
  }
  return [s.slice(0, start).trim(), fields];
}

function flatten(o, prefix, out) {
  for (const [k, v] of Object.entries(o)) {
    if (v && typeof v === "object" && !Array.isArray(v)) flatten(v, `${prefix}${k}.`, out);
    else out.push([`${prefix}${k}`, typeof v === "string" ? v : JSON.stringify(v)]);
  }
  return out;
}

const pickKey = (o, keys) => { for (const k of keys) if (o[k] != null && typeof o[k] !== "object") { const v = o[k]; delete o[k]; return v; } return null; };

function parseJson(text) {
  let o;
  try { o = JSON.parse(text); } catch { return null; }
  if (!o || typeof o !== "object" || Array.isArray(o)) return null;
  o = { ...o };
  const ts = pickKey(o, ["time", "timestamp", "ts", "@timestamp", "t"]);
  const level = levelOf(pickKey(o, ["level", "severity", "lvl", "levelname", "log.level", "severity_text"]));
  const msg = pickKey(o, ["msg", "message", "event", "log", "body"]);
  const target = pickKey(o, ["target", "logger", "logger_name", "caller", "name"]);
  return { ts, level, msg: msg == null ? "" : String(msg), target, fields: flatten(o, "", []), json: true };
}

/** One line: its time, level, target, message and fields, when it says them. */
export function parse(line) {
  const at = line.indexOf("{");
  if (at >= 0 && (at === 0 || DATE.test(line.slice(0, at)))) {
    const p = parseJson(line.slice(at));
    if (p) { p.ts ??= DATE.exec(line)?.[1] ?? null; return p; }
  }
  let rest = line, ts = null, level = null, target = null, context = null;
  const d = DATE.exec(rest);
  if (d) { ts = d[1]; rest = rest.slice(d[0].length); }
  const h = HEAD_LEVEL.exec(rest);
  if (h) { level = levelOf(h[1]); rest = rest.slice(h[0].length); }
  const tg = TARGET.exec(rest);
  if (tg && (ts || level)) {
    target = tg[1];
    context = rest.slice(0, tg.index).trim().replace(/:$/, "") || null;
    rest = rest.slice(tg.index + tg[0].length);
  }
  let [msg, fields] = splitFields(rest);
  if (!level) {
    const l = fields.find(([k]) => k === "level" || k === "lvl" || k === "severity");
    if (l && levelOf(l[1])) { level = levelOf(l[1]); fields = fields.filter((f) => f !== l); }
  }
  if (!msg) {
    const m = fields.find(([k]) => k === "msg" || k === "message");
    if (m) { msg = m[1]; fields = fields.filter((f) => f !== m); }
  }
  const t = fields.find(([k]) => k === "time" || k === "ts");
  if (!ts && t && DATE.test(t[1])) { ts = t[1]; fields = fields.filter((f) => f !== t); }
  return { ts, level, target, context, msg: msg || (fields.length ? "" : rest), fields };
}

/** A level guessed from the words, for lines that don't say one. */
const guessLevel = (l) => (/\b(error|fatal|panic|exception|fail(ed|ure)?)\b/i.test(l) ? "error" : /\bwarn(ing)?\b/i.test(l) ? "warn" : null);

/** Milliseconds from what the line says, else from what the API said (RFC 3339 from the kubelet, ns from Loki). */
function millis(parsed, apiTs) {
  const from = (v) => {
    if (v == null || v === "") return null;
    if (typeof v === "number" || /^\d+(\.\d+)?$/.test(String(v))) {
      const n = Number(v);
      return n > 1e17 ? n / 1e6 : n > 1e14 ? n / 1e3 : n > 1e11 ? n : n * 1000;
    }
    const ms = Date.parse(String(v).replace(" ", "T").replace(",", "."));
    return Number.isNaN(ms) ? null : ms;
  };
  return from(parsed.ts) ?? from(apiTs);
}

/** The tab's lines as entries, folding continuations into the entry above (per pod). Cached per load. */
export function entriesOf(tab) {
  const lines = tab.lines ?? [];
  if (tab.parsed?.lines === lines) return tab.parsed.list;
  const list = [], last = new Map();
  lines.forEach((l, i) => {
    const prev = last.get(l.pod ?? "");
    if (prev && (prev.level || prev.ts) && !DATE.test(l.line) && (CONTINUES.test(l.line) || !l.line.trim())) {
      const [text, fields] = splitFields(l.line);
      prev.more.push(fields.length && text ? `${/^\s*/.exec(l.line)[0]}${text}` : l.line);
      if (fields.length && text) prev.fields.push(...fields);
      prev.raw.push(l.line);
      return;
    }
    const p = parse(l.line);
    const e = { ...p, key: `${l.pod ?? ""}|${l.ts ?? ""}|${l.line}`, at: i, pod: l.pod, container: l.container,
      ms: millis(p, l.ts), guess: p.level ? null : guessLevel(l.line), more: [], raw: [l.line] };
    list.push(e);
    last.set(l.pod ?? "", e);
  });
  tab.parsed = { lines, list };
  return list;
}

const LEVEL_FILTERS = ["all", "warn", "error"];
const rank = (e) => ({ error: 2, warn: 1 })[e.level ?? e.guess] ?? 0;

/** The entries shown: by the level filter. */
export function visibleEntries(tab) {
  const all = entriesOf(tab), min = { warn: 1, error: 2 }[tab.levels] ?? 0;
  return min ? all.filter((e) => rank(e) >= min) : all;
}

/** The picked entries' lines, in order, for copying or asking an agent. */
export function pickedLines(tab) {
  if (!tab.picked?.size) return [];
  return entriesOf(tab).filter((e) => tab.picked.has(e.key)).flatMap((e) => e.raw.map((r, k) => (k === 0 && e.pod ? `${e.pod} ${r}` : r)));
}

/** Click picks one (again: none), ⌘/Ctrl-click adds or removes, Shift-click picks the range from the last pick. */
function pick(view, tab, list, idx, cx) {
  const m = view.mods;
  view.mods = null;
  const key = list[idx].key, sel = (tab.picked ??= new Set()), add = Boolean(m?.platform || m?.control);
  const from = m?.shift && tab.anchor ? list.findIndex((e) => e.key === tab.anchor) : -1;
  if (from >= 0) {
    if (!add) sel.clear();
    for (let j = Math.min(from, idx); j <= Math.max(from, idx); j++) sel.add(list[j].key);
  } else if (add) { if (sel.has(key)) sel.delete(key); else sel.add(key); }
  else if (sel.size === 1 && sel.has(key)) sel.clear();
  else { sel.clear(); sel.add(key); }
  tab.anchor = key;
  cx.notify();
}

const pad = (n, w = 2) => String(n).padStart(w, "0");
function time(ms, full = false) {
  if (ms == null) return "";
  const d = new Date(ms), now = new Date();
  const hms = `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  const day = d.toDateString() === now.toDateString() ? "" : `${d.toLocaleString("en", { month: "short" })} ${d.getDate()} `;
  return full ? `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hms}.${pad(d.getMilliseconds(), 3)}` : `${day}${hms}.${pad(d.getMilliseconds(), 3)}`;
}

const LEVEL_LOOK = { error: ["ERR", "ansi1"], warn: ["WRN", "ansi3"], info: ["INF", "ansi4"], debug: ["DBG", "dim"], trace: ["TRC", "dim"] };
const levelColor = (t, lv) => (lv ? t[LEVEL_LOOK[lv][1]] : t.dim);

function badge(t, e) {
  const lv = e.level;
  if (!lv) return div().w(30).flex_none();
  const c = levelColor(t, lv);
  return div().w(30).h(16).flex_none().flex().items_center().justify_center().rounded(4).text_size(9.5).font_semibold()
    .text_color(c).bg(tint(c, "26")).child(LEVEL_LOOK[lv][0]);
}

const fieldsText = (e) => e.fields.map(([k, v]) => `${k}=${v}`).join("  ");

export function logsBody(view, tab, t) {
  const font = view.font(), c = view.cluster(tab.cluster);
  const lines = tab.lines ?? [], all = entriesOf(tab), list = visibleEntries(tab);
  const picked = tab.picked ?? new Set();
  for (const k of picked) if (!all.some((e) => e.key === k)) picked.delete(k);
  tab.pickedLines = pickedLines(tab);
  const pods = [...new Set(lines.map((l) => l.pod))];
  const palette = [t.ansi4, t.ansi5, t.ansi6, t.ansi2, t.ansi3];
  const podColor = (p) => palette[Math.max(0, pods.indexOf(p)) % palette.length];
  const showPod = pods.length > 1 || lines.some((l) => l.container && l.container !== lines[0]?.container);
  // Pods of one workload differ by their last part: `api-58d5c57859-bzrc5` shows as `…bzrc5`.
  const podLabel = (p) => (pods.length > 1 && p?.includes("-") ? `…${p.split("-").pop()}` : p ?? "");
  const podW = pods.length > 1 ? 64 : 150, size = Math.max(11, font.font_size - 1);
  const timeW = Math.round(size * 0.62 * (list.some((e) => time(e.ms).length > 12) ? 19 : 12)) + 4;
  const podCell = (e) => h_flex().w(podW).flex_none().gap(5).items_center().min_w(0)
    .child(div().w(6).h(6).flex_none().rounded(3).bg(podColor(e.pod)))
    .child(div().min_w(0).truncate().text_color(t.muted).child(e.container && pods.length <= 1 ? e.container : podLabel(e.pod)));
  const edge = (e, on) => div().w(3).flex_none().h_full().bg(on ? t.accent : rank(e) === 2 ? t.ansi1 : rank(e) === 1 ? t.ansi3 : "#00000000");
  const rowBg = (e, on) => (on ? tint(t.accent, "24") : rank(e) === 2 ? tint(t.ansi1, "0c") : t.background);
  const msgColor = (e) => (!e.level && e.guess === "error" ? t.ansi1 : t.foreground);

  let body;
  if (tab.wrap) {
    // Wrapped: each entry whole (message, fields, the lines folded under it), the last 1000.
    const from = Math.max(0, list.length - 1000);
    body = div().id(`vigie-logs-${tab.id}`).size_full().overflow_y_scroll().track_scroll(tab.wrapScroll).font_family(font.font_family).text_size(size)
      .children(list.slice(from).map((e, k) => {
        const i = from + k, on = picked.has(e.key);
        return h_flex().id(`vigie-logw-${tab.id}-${i}`).items_stretch().cursor_pointer().border_b(1).border_color(tint(t.border, "66"))
          .bg(rowBg(e, on)).hover((s) => s.bg(on ? tint(t.accent, "30") : t.hover)).on_click((_e, cx) => pick(view, tab, list, i, cx))
          .child(edge(e, on))
          .child(h_flex().flex_1().min_w(0).px(10).py(4).gap(10).items_start()
            .child(div().w(timeW).flex_none().text_color(t.dim).child(time(e.ms)))
            .child(badge(t, e))
            .when(showPod, (x) => x.child(podCell(e)))
            .child(v_flex().flex_1().min_w(0).gap(2)
              .child(div().text_color(msgColor(e)).child(e.msg || " "))
              .when(e.more.length > 0, (x) => x.child(v_flex().pl(10).border_l(2).border_color(tint(levelColor(t, e.level ?? e.guess), "55")).text_color(t.muted)
                .children(e.more.slice(0, 40).map((m) => div().child(m || " ")))))
              .when(e.fields.length > 0, (x) => x.child(h_flex().flex_wrap().gap(12).text_size(size - 1)
                .children(e.fields.map(([k2, v]) => h_flex().gap(3).child(div().text_color(t.dim).child(`${k2}`)).child(div().text_color(t.muted).child(v))))))));
      }));
  } else {
    // One line each: the message, then its fields dimmed; the whole entry when picked.
    body = v_virtual_list(`vigie-logs-${tab.id}`, list.length, ROW, (i) => String(i), (range) => list.slice(range.start, range.end).map((e, k) => {
      const i = range.start + k, on = picked.has(e.key);
      return h_flex().id(`vigie-log-${tab.id}-${i}`).h(ROW).items_center().font_family(font.font_family).text_size(size)
        .bg(rowBg(e, on)).hover((s) => s.bg(on ? tint(t.accent, "30") : t.hover))
        .child(edge(e, on))
        .child(h_flex().flex_1().min_w(0).h_full().px(10).gap(10).items_center()
          .child(div().w(timeW).flex_none().text_color(t.dim).child(time(e.ms)))
          .child(badge(t, e))
          .when(showPod, (x) => x.child(podCell(e)))
          .child(div().min_w(0).max_w(900).truncate().text_color(msgColor(e)).child(e.msg || " "))
          .when(e.more.length > 0, (x) => x.child(div().flex_none().px(5).rounded(4).text_size(10).text_color(t.muted).bg(t.raised).child(`+${e.more.length}`)))
          .child(div().flex_1().min_w(0).truncate().text_color(t.dim).child(fieldsText(e))));
    })).size_full().track_scroll(tab.scroll).on_item_click((key, cx) => pick(view, tab, list, Number(key), cx));
  }

  return v_flex().size_full().min_h(0)
    .child(toolbar(t, [
      div().font_semibold().child(tab.pod ?? `${tab.wkind}/${tab.name}`),
      div().text_size(11.5).text_color(t.dim).child(tab.ns),
      seg(`vigie-logs-src-${tab.id}`, t, c?.logs ? ["pods", "backend"] : ["pods"], tab.source, (s, cx) => { tab.source = s; tab.picked = null; view.loadLogs(tab, cx); },
        (s) => (s === "pods" ? "Live" : `History · ${c.logs.split(" · ")[0]}`)),
      seg(`vigie-logs-since-${tab.id}`, t, SINCE, tab.since, (s, cx) => { tab.since = s; tab.picked = null; view.loadLogs(tab, cx); }),
      seg(`vigie-logs-lv-${tab.id}`, t, LEVEL_FILTERS, tab.levels ?? "all", (s, cx) => { tab.levels = s; view.followEnd(tab); cx.notify(); },
        (s) => ({ all: "All", warn: "Warnings", error: "Errors" })[s]),
      h_flex().h(28).w(150).px(8).items_center().rounded(6).border_1().border_color(t.border).key_context("VigieGrep")
        .child(Input.new(tab.grepInput).flex_1().h_full().text_size(12)),
    ], [
      view.button(`vigie-logs-wrap-${tab.id}`, tab.wrap ? "Wrap ✓" : "Wrap", (cx) => { tab.wrap = !tab.wrap; view.followEnd(tab); cx.notify(); }, { t }),
      view.button(`vigie-logs-follow-${tab.id}`, tab.follow ? "● Following" : "Follow", (cx) => { tab.follow = !tab.follow; if (tab.follow) view.loadLogs(tab, cx); cx.notify(); }, { t, color: tab.follow ? t.ansi2 : undefined }),
      view.button(`vigie-logs-copy-${tab.id}`, picked.size ? `Copy ${picked.size}` : "Copy", (cx) => {
        const out = picked.size ? tab.pickedLines : lines.map((l) => (showPod ? `${l.pod} ${l.line}` : l.line));
        view.copy(out.join("\n"), picked.size ? `${picked.size} entries` : `${lines.length} lines`, cx);
      }, { t }),
      view.button(`vigie-logs-ask-${tab.id}`, picked.size ? `Ask agent about ${picked.size}` : "Ask agent", (cx) => view.ask(tab, cx), { t, color: picked.size ? t.accent : undefined }),
    ]))
    .child(bars(view, tab, t))
    .when(Boolean(tab.error), (e) => e.child(errorBox(view, t, `vigie-logs-err-${tab.id}`, tab.error)))
    .when(!tab.error && !list.length, (e) => e.child(dimText(t, tab.loading ? "Loading…" : all.length ? "Nothing at this level." : "No lines.")))
    .when(list.length > 0, (e) => e.child(div().flex_1().min_h(0).relative().child(body).child(Scrollbar.vertical(`vigie-logs-${tab.id}`).absolute().inset_0())))
    .when(picked.size > 0, (e) => e.child(detail(view, tab, t, all.filter((x) => picked.has(x.key)), { font, size, podColor })))
    .child(h_flex().h(26).flex_none().px(12).gap(12).items_center().border_t(1).border_color(t.border).text_size(11).text_color(t.dim)
      .child(`${list.length}${list.length !== all.length ? ` of ${all.length}` : ""} entries`)
      .child(tab.query ? `query: ${tab.query}` : tab.source === "pods" ? `${pods.length} pod${pods.length === 1 ? "" : "s"}` : "")
      .child(picked.size ? div().text_color(t.accent).child(`${picked.size} picked`) : "click to pick · ⌘/Ctrl-click to add · Shift-click a range")
      .child(div().flex_1()).child(tab.loadedAt ? `updated ${clock(tab.loadedAt / 1000)}` : ""));
}

/** The picked entries: one whole (message, folded lines, fields as a table), or several as lines. */
function detail(view, tab, t, sel, { font, size, podColor }) {
  const clear = (cx) => { tab.picked = null; cx.notify(); };
  const head = h_flex().gap(8).items_center().text_size(11.5).text_color(t.muted);
  const box = v_flex().id(`vigie-logsel-${tab.id}`).max_h(300).flex_none().overflow_y_scroll().border_t(1).border_color(t.border).bg(t.raised).px(14).py(10).gap(8);
  const buttons = [
    view.button(`vigie-logsel-ask-${tab.id}`, "Ask agent", (cx) => view.ask(tab, cx), { t, color: t.accent }),
    view.button(`vigie-logsel-copy-${tab.id}`, "Copy", (cx) => view.copy(tab.pickedLines.join("\n"), sel.length === 1 ? "the entry" : `${sel.length} entries`, cx), { t }),
    view.button(`vigie-logsel-close-${tab.id}`, "✕", clear, { t }),
  ];
  if (sel.length > 1) {
    return box.child(head.child(div().font_semibold().text_color(t.foreground).child(`${sel.length} entries picked`)).child(div().flex_1()).children(buttons))
      .child(v_flex().font_family(font.font_family).text_size(size).gap(2)
        .children(sel.slice(0, 200).map((e, i) => h_flex().gap(10).min_w(0)
          .child(div().flex_none().text_color(t.dim).child(time(e.ms)))
          .child(badge(t, e))
          .child(div().flex_1().min_w(0).truncate().child(copyable(`vigie-logsel-l-${tab.id}-${i}`, e.msg || e.raw[0])))))
        .when(sel.length > 200, (x) => x.child(div().text_color(t.dim).child(`and ${sel.length - 200} more`))));
  }
  const e = sel[0];
  return box
    .child(head.child(badge(t, e)).child(div().text_color(t.foreground).child(time(e.ms, true)))
      .when(Boolean(e.pod), (x) => x.child(h_flex().gap(5).items_center().child(div().w(6).h(6).rounded(3).bg(podColor(e.pod)))
        .child(div().child([e.pod, e.container].filter(Boolean).join(" · ")))))
      .child(div().flex_1()).children(buttons))
    .when(Boolean(e.target || e.context), (x) => x.child(div().text_size(11).text_color(t.dim).child([e.context, e.target].filter(Boolean).join(" · "))))
    .child(v_flex().font_family(font.font_family).text_size(size).child(copyable(`vigie-logsel-msg-${tab.id}`, e.msg || e.raw.join("\n"))))
    .when(e.more.length > 0, (x) => x.child(v_flex().p(8).rounded(6).bg(t.background).font_family(font.font_family).text_size(size - 1).text_color(t.muted)
      .child(copyable(`vigie-logsel-more-${tab.id}`, e.more.join("\n")))))
    .when(e.fields.length > 0, (x) => x.child(v_flex().gap(1).font_family(font.font_family).text_size(size - 1)
      .children(e.fields.map(([k, v], i) => h_flex().gap(12).items_start()
        .child(div().w(200).flex_none().truncate().text_color(t.dim).child(k))
        .child(div().flex_1().min_w(0).child(copyable(`vigie-logsel-f-${tab.id}-${i}`, v)))))));
}
