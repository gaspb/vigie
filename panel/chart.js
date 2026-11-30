// Small charts drawn with boxes: one bar per point, the last one brighter, hover for its value.
import { div } from "gpui-kit";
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

export const clock = (ts) => {
  const d = new Date(ts * 1000);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};

/**
 * `points`: [[unix seconds, value]]. `error`: shown instead of the bars. `note`: a line under the
 * title (the query, the pods).
 */
export function barChart(id, points, { t, title, color, format = num, height = 56, error, note, onClick, bare = false }) {
  const vals = (points ?? []).map((p) => p[1]).filter((v) => Number.isFinite(v));
  const max = vals.length ? Math.max(...vals) : 0, last = vals.length ? vals[vals.length - 1] : null;
  const c = color ?? t.accent, scale = max > 0 ? height / max : 0;
  const head = h_flex().gap(8).items_center().text_size(11.5)
    .child(div().flex_1().min_w(0).truncate().text_color(t.muted).child(title))
    .when(vals.length > 0, (e) => e
      .child(div().font_semibold().text_color(t.foreground).child(format(last)))
      .child(div().text_color(t.dim).child(`max ${format(max)}`)));
  let body;
  if (error) body = div().h(height).text_size(11).text_color(t.ansi1).truncate().child(error);
  else if (!vals.length) body = div().h(height).flex().items_center().text_size(11).text_color(t.dim).child(points ? "no data" : "loading…");
  else {
    const n = points.length;
    body = v_flex().gap(2)
      .child(h_flex().id(`${id}-bars`).h(height).items_end().gap(1)
        .children(points.map((p, i) => div().id(`${id}-${i}`).flex_1().min_w(0).rounded(1)
          .h(Number.isFinite(p[1]) ? Math.max(1, Math.round(p[1] * scale)) : 0)
          .bg(tint(c, i === n - 1 ? "ff" : "99")).hover((s) => s.bg(c))
          .tooltip(`${format(p[1])} · ${clock(p[0])}`))))
      .child(h_flex().text_size(10).text_color(t.dim).child(div().child(clock(points[0][0]))).child(div().flex_1()).child(div().child(clock(points[n - 1][0]))));
  }
  return v_flex().id(id).gap(6).min_w(0).when(!bare, (e) => e.p(10).rounded(8).border_1().border_color(t.border))
    .when(Boolean(onClick), (e) => e.cursor_pointer().hover((s) => s.bg(t.hover)).on_click((_e, cx) => onClick(cx)))
    .child(head)
    .when(Boolean(note), (e) => e.child(div().text_size(10.5).text_color(t.dim).truncate().child(note)))
    .child(body);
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
