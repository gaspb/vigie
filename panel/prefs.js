// What you chose for the tree, per cluster: pinned and hidden items, sections opened or closed.
// Kept in this panel's localStorage: a viewer's convenience, not vigie's config.
// Items: `app:<ns>/<name>`, `ns:<name>`, `w:<Kind>/<ns>/<name>`.

const KEY = "vigie:prefs";

function all() {
  try { return JSON.parse(localStorage.getItem(KEY) ?? "{}") ?? {}; } catch { return {}; }
}

function save(p) {
  try { localStorage.setItem(KEY, JSON.stringify(p)); } catch {}
}

export function prefs(cluster) {
  const p = all()[cluster] ?? {};
  return { pins: p.pins ?? [], hidden: p.hidden ?? [], sections: p.sections ?? {}, views: p.views ?? [] };
}

function update(cluster, fn) {
  const p = all();
  const mine = prefs(cluster);
  fn(mine);
  p[cluster] = mine;
  save(p);
}

export function toggleIn(cluster, list, item) {
  update(cluster, (p) => {
    p[list] = p[list].includes(item) ? p[list].filter((x) => x !== item) : [...p[list], item];
  });
}

/** A section's state: true open, false closed, undefined for its default. */
export function setSection(cluster, section, open) {
  update(cluster, (p) => { p.sections[section] = open; });
}

/** A removed cluster's choices go with it (a cluster added again under its name starts afresh). */
export function forget(cluster) {
  const p = all();
  delete p[cluster];
  save(p);
}

/** A view pinned to the sidebar: `{key, title, spec}`, `spec` what reopens it. */
export function toggleView(cluster, view) {
  update(cluster, (p) => {
    p.views = p.views.some((v) => v.key === view.key) ? p.views.filter((v) => v.key !== view.key) : [...p.views, view];
  });
}
