import type { SeriesPoint } from "../data/types";
import { h, svg, type Child } from "../dom/h";
import { formatCompact, formatCount } from "../format";

/** One kind in a stacked chart: its key in the series, its name, and which of the design system's chart colours it takes. */
export type StackKey = { key: string; label: string; colour: 1 | 2 | 3 | 4 | 5 | 6 };

/** A chart's step: a bar per minute, half hour, hour, or day. */
export type ChartStep = "1m" | "30m" | "1h" | "1d";
const STEP_MS: Record<ChartStep, number> = { "1m": 60_000, "30m": 1_800_000, "1h": 3_600_000, "1d": 86_400_000 };
const STEP_NOUN: Record<ChartStep, string> = { "1m": "minute", "30m": "half hour", "1h": "hour", "1d": "day" };

const W_SLOT = 10;
const H = 140;
let made = 0;

/** Every step from `from` up to `to`, so a step with nothing in it is an empty slot rather than a gap closed up. */
export function steps(from: string, to: string, step: ChartStep): string[] {
  const width = STEP_MS[step];
  const out: string[] = [];
  const start = Math.floor(Date.parse(from) / width) * width;
  for (let t = start; t < Date.parse(to); t += width) out.push(new Date(t).toISOString());
  return out;
}

/** The kinds' totals over the whole range, for the legend. */
export function totalsBy(points: SeriesPoint[], keys: StackKey[]): Record<string, number> {
  const out: Record<string, number> = Object.fromEntries(keys.map((k) => [k.key, 0]));
  for (const p of points) for (const k of keys) out[k.key]! += p.by[k.key] ?? 0;
  return out;
}

const HOUR_LABEL = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone: "UTC" });
const DAY_LABEL = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", timeZone: "UTC" });

/**
 * A count over time, each step a bar stacked by kind in the design system's
 * chart colours, with a legend that names each kind and its total, so
 * colour is never the only way to tell them apart. Kinds with nothing in
 * the range are left out of the legend. With `partialLast`, the last step
 * is still under way (today): drawn lighter and said so in its tip.
 */
export function stackedBars({
  title,
  points,
  keys,
  from,
  to,
  step,
  partialLast = false,
}: {
  title: string;
  points: SeriesPoint[];
  keys: StackKey[];
  from: string;
  to: string;
  step: ChartStep;
  partialLast?: boolean;
}): HTMLElement {
  const id = `hv-bars-${++made}`;
  const all = steps(from, to, step);
  const byStart = new Map(points.map((p) => [new Date(p.start).toISOString(), p]));
  const totals = totalsBy(points, keys);
  const shown = keys.filter((k) => (totals[k.key] ?? 0) > 0);
  const top = Math.max(1, ...points.map((p) => shown.reduce((n, k) => n + (p.by[k.key] ?? 0), 0)));
  const y = (v: number) => (H - 2) * (v / top);
  const label = (iso: string) => (step === "1d" ? DAY_LABEL.format(new Date(iso)) : HOUR_LABEL.format(new Date(iso)));
  const busiest = points.reduce<SeriesPoint | undefined>((a, b) => (!a || b.total > a.total ? b : a), undefined);
  const summary =
    points.length === 0
      ? `${title}: none in this range`
      : `${title}: ${shown.map((k) => `${k.label} ${formatCount(totals[k.key]!)}`).join(", ")}; busiest ${STEP_NOUN[step]} ${label(busiest!.start)} with ${formatCount(busiest!.total)}`;
  const marks = all.length ? [all[0]!, all[Math.floor((all.length - 1) / 2)]!, all[all.length - 1]!] : [];
  const width = W_SLOT * all.length;
  return h(
    "figure",
    { class: "hv-bars", "aria-labelledby": `${id}-t` },
    h(
      "figcaption",
      { class: "hv-bars-head" },
      h("span", { id: `${id}-t`, class: "hv-bars-title" }, title),
      h(
        "ul",
        { class: "hv-bars-legend" },
        shown.map((k) =>
          h(
            "li",
            null,
            h("span", { class: "hv-bars-swatch", style: { background: `var(--hv-chart-${k.colour})` }, "aria-hidden": "true" }),
            `${k.label} `,
            h("span", { class: "hv-bars-total" }, formatCompact(totals[k.key]!)),
          ),
        ),
      ),
    ),
    h(
      "div",
      { class: "hv-bars-plot" },
      h("span", { class: "hv-bars-top" }, formatCompact(top)),
      svg(
        "svg",
        { viewBox: `0 0 ${W_SLOT * Math.max(1, all.length)} ${H}`, preserveAspectRatio: "none", role: "img", "aria-label": summary },
        svg("line", { class: "hv-bars-grid", x1: 0, x2: width, y1: 1, y2: 1 }),
        svg("line", { class: "hv-bars-base", x1: 0, x2: width, y1: H - 0.5, y2: H - 0.5 }),
        all.map((start, i) => {
          const p = byStart.get(start);
          if (!p) return null;
          let base = H;
          const underWay = partialLast && i === all.length - 1;
          return svg(
            "g",
            { class: underWay ? "hv-bars-partial" : undefined },
            svg("title", null, `${label(start)}${underWay ? " so far" : ""}: ${shown.map((k) => `${k.label} ${formatCount(p.by[k.key] ?? 0)}`).join(", ")}`),
            shown.map((k) => {
              const height = y(p.by[k.key] ?? 0);
              base -= height;
              if (height <= 0) return null;
              const rect = svg("rect", { class: "hv-bars-seg", x: i * W_SLOT + 1.5, y: base, width: W_SLOT - 3, height });
              rect.style.setProperty("fill", `var(--hv-chart-${k.colour})`);
              return rect;
            }),
          );
        }),
      ),
    ),
    h(
      "div",
      { class: "hv-bars-axis", "aria-hidden": "true" },
      marks.map((m) => h("span", null, label(m))),
    ),
  );
}

/** A ranked list with a bar against the first: a "top N". */
export function topList({
  title,
  rows,
  empty,
  format = formatCompact,
}: {
  title: string;
  rows: { label: Child; value: number; note?: string }[];
  empty: string;
  format?: (n: number) => string;
}): HTMLElement {
  const id = `hv-top-${++made}`;
  const max = Math.max(1, ...rows.map((r) => r.value));
  return h(
    "section",
    { class: "hv-top", "aria-labelledby": `${id}-t` },
    h("h3", { id: `${id}-t`, class: "hv-top-title" }, title),
    rows.length === 0
      ? h("p", { class: "hv-sub" }, empty)
      : h(
          "ol",
          { class: "hv-top-list" },
          rows.map((r) =>
            h(
              "li",
              null,
              h("span", { class: "hv-top-label" }, r.label, r.note && h("span", { class: "hv-top-note" }, r.note)),
              h("span", { class: "hv-top-bar", "aria-hidden": "true" }, h("span", { style: { width: `${Math.max(1, (r.value / max) * 100)}%` } })),
              h("span", { class: "hv-top-value" }, format(r.value)),
            ),
          ),
        ),
  );
}
