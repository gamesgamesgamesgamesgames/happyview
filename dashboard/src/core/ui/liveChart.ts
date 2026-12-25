import { svg, h } from "../dom/h";

/** One reading taken by this page. `value` null is a reading the instance didn't have (lag before the first event). */
export type LiveSample = { at: number; value: number | null };

/** How long a live chart keeps: five minutes of 5-second readings. */
export const LIVE_WINDOW_MS = 5 * 60_000;

/** A gap longer than this (a hidden tab pauses the poll) breaks the line rather than joining across it. */
export const LIVE_GAP_MS = 12_000;

/** The readings with `next` added (a repeat of the last reading's time is skipped), minus those older than the window. */
export function addSample(samples: LiveSample[], next: LiveSample, windowMs = LIVE_WINDOW_MS): LiveSample[] {
  const last = samples[samples.length - 1];
  const gap = last && next.at - last.at > LIVE_GAP_MS ? [{ at: last.at + 1, value: null }] : [];
  const kept = last && last.at === next.at ? samples : [...samples, ...gap, next];
  return kept.filter((s) => s.at > next.at - windowMs);
}

/** A round top for the scale: 1, 2 or 5 times a power of ten, at or above `max`. */
export function niceTop(max: number): number {
  if (!(max > 0)) return 1;
  const p = 10 ** Math.floor(Math.log10(max));
  return [1, 2, 5, 10].map((m) => m * p).find((v) => v >= max)!;
}

/** The readings with no reading beside them, which a line can't draw. */
export function lone(samples: LiveSample[]): LiveSample[] {
  return samples.filter((sm, i) => sm.value !== null && (samples[i - 1]?.value ?? null) === null && (samples[i + 1]?.value ?? null) === null);
}

const W = 600;
const H = 120;
let made = 0;

/**
 * A line of what this browser has read since the page opened: no history
 * from the instance, so the chart says so in its caption. Gaps (null) break
 * the line rather than drawing it through zero.
 */
export function liveChart({ title, samples, format, now }: { title: string; samples: LiveSample[]; format: (v: number) => string; now: number }): HTMLElement {
  const id = `hv-live-${++made}`;
  const values = samples.map((s) => s.value).filter((v): v is number => v !== null);
  const top = niceTop(Math.max(0, ...values));
  const x = (at: number) => W - ((now - at) / LIVE_WINDOW_MS) * W;
  const y = (v: number) => H - (v / top) * (H - 2) - 1;
  const runs: string[] = [];
  let run = "";
  for (const s of samples) {
    if (s.value === null) {
      if (run) runs.push(run);
      run = "";
      continue;
    }
    run += `${run ? "L" : "M"}${x(s.at).toFixed(1)},${y(s.value).toFixed(1)}`;
  }
  if (run) runs.push(run);
  const latest = [...samples].reverse().find((s) => s.value !== null)?.value;
  const label =
    values.length === 0
      ? `${title}: no readings yet`
      : `${title} since this page opened: now ${format(latest!)}, highest ${format(Math.max(...values))}, lowest ${format(Math.min(...values))}`;
  return h(
    "figure",
    { class: "hv-live-chart", "aria-labelledby": `${id}-t` },
    h(
      "figcaption",
      { class: "hv-live-chart-head" },
      h("span", { id: `${id}-t`, class: "hv-live-chart-title" }, title),
      h("span", { class: "hv-live-chart-now" }, latest === undefined || latest === null ? "—" : format(latest)),
    ),
    h(
      "div",
      { class: "hv-live-chart-plot" },
      h("span", { class: "hv-live-chart-top" }, format(top)),
      svg(
        "svg",
        { viewBox: `0 0 ${W} ${H}`, preserveAspectRatio: "none", role: "img", "aria-label": label },
        svg("line", { class: "hv-live-chart-grid", x1: 0, x2: W, y1: 1, y2: 1 }),
        svg("line", { class: "hv-live-chart-base", x1: 0, x2: W, y1: H - 0.5, y2: H - 0.5 }),
        runs.map((d) => svg("path", { class: "hv-live-chart-line", d })),
        // A reading with no neighbour: a short level stroke, which stays even where a circle would stretch.
        lone(samples).map((sm) => svg("path", { class: "hv-live-chart-line", d: `M${(x(sm.at) - 4).toFixed(1)},${y(sm.value!).toFixed(1)}h8` })),
      ),
    ),
    h("div", { class: "hv-live-chart-axis", "aria-hidden": "true" }, h("span", null, "5 min ago"), h("span", null, "now")),
  );
}
