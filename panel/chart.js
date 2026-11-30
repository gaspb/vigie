// Small charts drawn with boxes: one bar per point, the last one brighter, hover for its value.
import { div, PathBuilder } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";

/** `color` (#rgb, #rrggbb or #rrggbbaa) at `alpha` (two hex digits), replacing any alpha it had. */
export function tint(color, alpha) {
  if (typeof color !== "string" || !color.startsWith("#")) return color;
  const hex = color.length === 4 ? "#" + [...color.slice(1)].map((c) => c + c).join("") : color.slice(0, 7);
  return hex + alpha;
}

const num = (v) => {
  if (v === null || v === undefined || Number.isNaN(v)) return "–";
  const a = Math.abs(v);
  if (a >= 1e9) return `${(v / 1e9).toFixed(2)}G`;
  if (a >= 1e6) return `${(v / 1e6).toFixed(2)}M`;
  if (a >= 1e3) return `${(v / 1e3).toFixed(1)}k`;
  if (a >= 10 || a === 0) return v.toFixed(a >= 100 ? 0 : 1);
  return v.toPrecision(2);
};

export const fmt = {
  num,
  cores: (v) => (v === null || v === undefined ? "–" : v >= 1 ? `${v.toFixed(2)} cores` : v >= 0.01 ? `${Math.round(v * 1000)}m` : `${(v * 1000).toFixed(1)}m`),
  bytes: (v) => {
    if (v === null || v === undefined) return "–";
    if (v >= 2 ** 30) return `${(v / 2 ** 30).toFixed(2)} GiB`;
    if (v >= 2 ** 20) return `${Math.round(v / 2 ** 20)} MiB`;
    return `${Math.round(v / 1024)} KiB`;
  },
  /** For a PromQL query: bytes, seconds, a ratio, or a number, from its metric's name. */
  guess: (query) => {
    if (/bytes/.test(query)) return fmt.bytes;
    if (/cpu_usage_seconds/.test(query)) return fmt.cores;
    if (/histogram_quantile|_seconds/.test(query)) return (v) => (v === null || v === undefined ? "–" : v >= 1 ? `${v.toFixed(2)} s` : `${Math.round(v * 1000)} ms`);
    return num;
  },
};

/** A Grafana unit (`bytes`, `percentunit`, `s`, `reqps`…) as a formatter; CPU panels without one in cores. */
export function grafanaUnit(unit, title = "") {
  const suffix = (f, sfx) => (v) => (v === null || v === undefined ? "–" : `${f(v)}${sfx}`);
  switch (unit) {
    case "bytes": case "decbytes": return fmt.bytes;
    case "Bps": case "binBps": return suffix(fmt.bytes, "/s");
    case "bps": case "binbps": return suffix(num, " b/s");
    case "percentunit": return suffix((v) => (v * 100).toFixed(1), "%");
    case "percent": return suffix((v) => v.toFixed(1), "%");
    case "s": return fmt.guess("_seconds");
    case "ms": return suffix(num, " ms");
    case "reqps": case "ops": case "rps": return suffix(num, "/s");
    case "pps": return suffix(num, " p/s");
    default: return /cpu/i.test(title) && !/throttl|%/i.test(title) ? fmt.cores : num;
  }
}

export const clock = (ts, seconds = false) => {
  const d = new Date(ts * 1000), two = (n) => String(n).padStart(2, "0");
  return `${two(d.getHours())}:${two(d.getMinutes())}${seconds ? `:${two(d.getSeconds())}` : ""}`;
};

const pct = (n) => `${Math.max(0, Math.min(100, n)).toFixed(2)}%`;

// Where the pointer is over each chart: chart id → the index of the nearest point.
const hovers = new Map();

/** Lines (and the area under the first) for several series, drawn as paths: a handful of
 *  elements whatever the number of points. Hovering shows the values at the nearest time. */
function plot(id, series, { t, height, colors, format, area = true }) {
  const all = series.flatMap((s) => s.points.map((p) => p[1]).filter(Number.isFinite));
  const max = all.length ? Math.max(...all, 0) : 0, min = Math.min(0, ...all);
  const span = max - min || 1;
  const times = [...new Set(series.flatMap((s) => s.points.map((p) => p[0])))].sort((a, b) => a - b);
  const t0 = times[0], t1 = times[times.length - 1], dt = t1 - t0 || 1;
  const xOf = (ts) => ((ts - t0) / dt) * 100;
  const xy = (p) => [pct(xOf(p[0])), pct(100 - ((p[1] - min) / span) * 94 - 3)];
  const layers = [];
  series.forEach((s, k) => {
    const pts = s.points.filter((p) => Number.isFinite(p[1]));
    if (!pts.length) return;
    const color = colors[k % colors.length];
    if (area && k === 0 && pts.length > 1) {
      const poly = [[xy(pts[0])[0], "100%"], ...pts.map(xy), [xy(pts[pts.length - 1])[0], "100%"]];
      layers.push(window.paint_path(PathBuilder.fill().add_polygon(poly, true).build(), tint(color, "22")).absolute().top(0).left(0).size_full());
    }
    let b = PathBuilder.stroke(1.5);
    pts.forEach((p, i) => { const [x, y] = xy(p); b = i ? b.line_to(x, y) : b.move_to(x, y); });
    if (pts.length === 1) { const [x, y] = xy(pts[0]); b = b.line_to(x, y); }
    layers.push(window.paint_path(b.build(), color).absolute().top(0).left(0).size_full());
  });
  const at = hovers.get(id);
  if (at !== undefined && times[at] !== undefined) {
    const ts = times[at], x = xOf(ts);
    const near = (s) => s.points.reduce((best, p) => (Math.abs(p[0] - ts) < Math.abs(best[0] - ts) ? p : best), s.points[0]);
    layers.push(div().absolute().top(0).h_full().w(1).left(pct(x)).bg(t.muted));
    const box = v_flex().absolute().top(0).px(6).py(4).gap(1).rounded(5).bg(t.popover).border_1().border_color(t.border).text_size(10.5).max_w(260)
      .child(div().text_color(t.dim).child(clock(ts, true)))
      .children(series.slice(0, 6).map((s, k) => h_flex().gap(5).items_center()
        .child(div().w(6).h(6).rounded(3).flex_none().bg(colors[k % colors.length]))
        .when(series.length > 1, (e) => e.child(div().flex_1().min_w(0).truncate().text_color(t.muted).child(s.name || "value")))
        .child(div().flex_none().font_semibold().text_color(t.foreground).child(format(near(s)?.[1])))));
    layers.push(x < 60 ? box.left(pct(x + 1)) : box.right(pct(100 - x + 1)));
  }
  return div().id(`${id}-plot`).relative().h(height).w_full().children(layers)
    .on_mouse_move((e, cx) => {
      const w = e.bounds?.width || 1, f = Math.max(0, Math.min(1, (e.local_position?.x ?? 0) / w));
      const target = t0 + f * dt;
      let best = 0;
      for (let i = 1; i < times.length; i++) if (Math.abs(times[i] - target) < Math.abs(times[best] - target)) best = i;
      if (hovers.get(id) !== best) { hovers.set(id, best); cx.notify(); }
    })
    .on_hover((on, cx) => { if (!on && hovers.delete(id)) cx.notify(); });
}

/**
 * One series as a line chart: `points` [[unix seconds, value]]. `error` shows instead; `note` is
 * a line under the title (the query). `bare`: without its own border (inside a card).
 */
export function barChart(id, points, { t, title, color, format = num, height = 56, error, note, onClick, bare = false }) {
  return lineChart(id, points ? [{ name: title, points }] : null, { t, title, colors: [color ?? t.accent], format, height, error, note, onClick, bare, legend: false });
}

/** Several series in one chart, with a legend of their last values. */
export function lineChart(id, series, { t, title, colors, format = num, height = 56, error, note, onClick, bare = false, legend = true, more = 0 }) {
  const palette = colors ?? [t.accent, t.ansi2, t.ansi5, t.ansi3, t.ansi6, t.ansi4];
  const list = (series ?? []).filter((s) => s.points?.some((p) => Number.isFinite(p[1])));
  const vals = list.flatMap((s) => s.points.map((p) => p[1]).filter(Number.isFinite));
  const last = list[0]?.points.filter((p) => Number.isFinite(p[1])).at(-1)?.[1];
  const max = vals.length ? Math.max(...vals) : null;
  const head = h_flex().gap(8).items_center().text_size(11.5)
    .child(div().flex_1().min_w(0).truncate().text_color(t.muted).child(title ?? ""))
    .when(list.length === 1 || !legend, (e) => e.when(last !== undefined, (e) => e.child(div().font_semibold().text_color(t.foreground).child(format(last)))))
    .when(max !== null, (e) => e.child(div().text_color(t.dim).child(`max ${format(max)}`)))
    .when(more > 0, (e) => e.child(div().text_size(10.5).text_color(t.dim).child(`+${more} more`)));
  let body;
  if (error) body = div().h(height).text_size(11).text_color(t.ansi1).truncate().child(error);
  else if (!list.length) body = div().h(height).flex().items_center().text_size(11).text_color(t.dim).child(series ? "no data" : "loading…");
  else {
    const times = list.flatMap((s) => s.points.map((p) => p[0]));
    body = v_flex().gap(2)
      .child(plot(id, list, { t, height, colors: palette, format }))
      .child(h_flex().text_size(10).text_color(t.dim).child(div().child(clock(Math.min(...times)))).child(div().flex_1()).child(div().child(clock(Math.max(...times)))));
  }
  const legendRows = legend && list.length > 1 ? list.slice(0, 4).map((s, i) => h_flex().gap(6).items_center().text_size(10.5).min_w(0)
    .child(div().w(8).h(2).flex_none().bg(palette[i % palette.length]))
    .child(div().flex_1().min_w(0).truncate().text_color(t.muted).child(s.name || "value"))
    .child(div().flex_none().text_color(t.foreground).child(format(s.points.filter((p) => Number.isFinite(p[1])).at(-1)?.[1])))) : [];
  return v_flex().id(id).gap(6).min_w(0).when(!bare, (e) => e.p(10).rounded(8).border_1().border_color(t.border))
    .when(Boolean(onClick), (e) => e.cursor_pointer().hover((s) => s.bg(t.hover)).on_click((_e, cx) => onClick(cx)))
    .child(head)
    .when(Boolean(note), (e) => e.child(div().text_size(10.5).text_color(t.dim).truncate().child(note)))
    .child(body)
    .children(legendRows);
}

/** Several series: one chart each, at most `max`, named by the labels that differ. */
export function seriesCharts(id, series, { t, format, max = 6, colors }) {
  const keys = new Set();
  for (const s of series) for (const k of Object.keys(s.labels)) keys.add(k);
  const differing = [...keys].filter((k) => new Set(series.map((s) => s.labels[k])).size > 1);
  const name = (s) => differing.length ? differing.map((k) => `${k}=${s.labels[k] ?? ""}`).join(" ") : Object.entries(s.labels).map(([k, v]) => `${k}=${v}`).join(" ") || "value";
  const palette = colors ?? [t.accent, t.ansi2, t.ansi5, t.ansi3, t.ansi6, t.ansi4];
  return series.slice(0, max).map((s, i) => barChart(`${id}-${i}`, s.points, { t, title: name(s), format, color: palette[i % palette.length] }));
}
