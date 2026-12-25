import { h, svg } from "../dom/h";
import { formatMs } from "../format";
import { steps, type ChartStep } from "./bars";
import { niceTop } from "./liveChart";

export type RunTimePoint = { start: string; p50Ms: number | null; p95Ms: number | null; maxMs: number | null };

const W_SLOT = 10;
const H = 140;
let made = 0;

const LINES = [
  { key: "p50Ms", label: "p50", colour: 1 },
  { key: "p95Ms", label: "p95", colour: 2 },
  { key: "maxMs", label: "Max", colour: null },
] as const;

/**
 * The scale's top: three times the highest p95, or the highest max if that's
 * lower, rounded up. Scaling to max would let one slow run flatten p50 and
 * p95 against the floor, so a max above the top runs along the top edge.
 */
export function runTimeTop(points: RunTimePoint[]): number {
  const p95 = Math.max(0, ...points.map((p) => p.p95Ms ?? 0));
  const max = Math.max(p95, ...points.map((p) => p.maxMs ?? 0));
  return niceTop(p95 > 0 ? Math.min(max, p95 * 3) : max);
}

/** Path data for one line over the slots: a gap breaks it, and a value alone between gaps is a short level stroke. */
export function linePath(values: (number | null)[], y: (v: number) => number): string {
  let d = "";
  values.forEach((v, i) => {
    if (v === null) return;
    const x = i * W_SLOT + W_SLOT / 2;
    const before = values[i - 1] ?? null;
    const after = values[i + 1] ?? null;
    if (before === null && after === null) d += `M${x - 4},${y(v).toFixed(1)}h8`;
    else d += `${before === null ? "M" : "L"}${x},${y(v).toFixed(1)}`;
  });
  return d;
}

const HOUR_LABEL = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone: "UTC" });
const DAY_LABEL = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", timeZone: "UTC" });

/** How long runs took per step: p50 and p95 as lines in the chart colours, and max as a grey dash. */
export function runTimeChart({ points, from, to, step }: { points: RunTimePoint[]; from: string; to: string; step: ChartStep }): HTMLElement {
  const id = `hv-run-time-${++made}`;
  const all = steps(from, to, step);
  const byStart = new Map(points.map((p) => [new Date(p.start).toISOString(), p]));
  const top = runTimeTop(points);
  const y = (v: number) => H - 1 - (Math.min(v, top) / top) * (H - 2);
  const label = (iso: string) => (step === "1d" ? DAY_LABEL.format(new Date(iso)) : HOUR_LABEL.format(new Date(iso)));
  const ms = (v: number | null) => (v === null ? "no runs" : formatMs(v));
  const p95s = points.map((p) => p.p95Ms).filter((v): v is number => v !== null);
  const slowest = Math.max(0, ...points.map((p) => p.maxMs ?? 0));
  const summary = p95s.length === 0 ? "Run time: no runs in this range" : `Run time: p95 from ${formatMs(Math.min(...p95s))} to ${formatMs(Math.max(...p95s))}, slowest run ${formatMs(slowest)}`;
  const width = W_SLOT * Math.max(1, all.length);
  const marks = all.length ? [all[0]!, all[Math.floor((all.length - 1) / 2)]!, all[all.length - 1]!] : [];
  return h(
    "figure",
    { class: "hv-bars hv-run-time", "aria-labelledby": `${id}-t` },
    h(
      "figcaption",
      { class: "hv-bars-head" },
      h("span", { id: `${id}-t`, class: "hv-bars-title" }, "Run time"),
      h(
        "ul",
        { class: "hv-bars-legend" },
        LINES.map((line) => h("li", null, h("span", { class: `hv-run-time-key hv-run-time-key--${line.key}`, "aria-hidden": "true" }), line.label)),
      ),
    ),
    h(
      "div",
      { class: "hv-bars-plot" },
      h("span", { class: "hv-bars-top" }, formatMs(top)),
      svg(
        "svg",
        { viewBox: `0 0 ${width} ${H}`, preserveAspectRatio: "none", role: "img", "aria-label": summary },
        svg("line", { class: "hv-bars-grid", x1: 0, x2: width, y1: 1, y2: 1 }),
        svg("line", { class: "hv-bars-base", x1: 0, x2: width, y1: H - 0.5, y2: H - 0.5 }),
        [...LINES].reverse().map((line) => svg("path", { class: `hv-run-time-line hv-run-time-line--${line.key}`, d: linePath(all.map((start) => byStart.get(start)?.[line.key] ?? null), y) })),
        all.map((start, i) => {
          const p = byStart.get(start);
          if (!p) return null;
          return svg(
            "rect",
            { class: "hv-run-time-slot", x: i * W_SLOT, y: 0, width: W_SLOT, height: H },
            svg("title", null, `${label(start)}: p50 ${ms(p.p50Ms)}, p95 ${ms(p.p95Ms)}, max ${ms(p.maxMs)}`),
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
