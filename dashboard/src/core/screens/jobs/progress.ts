import type { Job, JobProgress } from "../../data/types";
import { badge } from "../../dom/bits";
import { h, stat, svg } from "../../dom/h";
import { formatCount } from "../../format";
import { backfillProgress, formatSeconds, jobNote, jobOutcome, runByExecutor } from "./jobFormat";
import { rateText, recordsLine, stageLabel, type ProgressPoint } from "./stats";

const fill = (fraction: number, className?: string) => h("span", { class: className, style: { width: `${fraction * 100}%` } });

const bar = (attrs: Record<string, string | number>, ...fills: HTMLElement[]) => h("div", { class: "hv-progress-bar", ...attrs }, ...fills);

/**
 * A backfill's own progress: a bar, the count against the total, the rate
 * and the time left. Its repos left to the collections' own backfills say so.
 */
export function backfillProgressView(job: Job): HTMLElement | null {
  const progress = backfillProgress(job);
  if (!progress) return null;
  if (jobOutcome(job).handedOff) {
    return h("p", { class: "hv-progress-line" }, h("span", { class: "hv-sub" }, `Handled by the network store's backfill. ${jobNote(job) ?? ""}`));
  }
  const percent = Math.floor(progress.fraction * 100);
  // Finished with some left out: done, not partway.
  const estimate = progress.estimate || runByExecutor(job);
  if (estimate && job.status === "completed") {
    return h(
      "div",
      { class: "hv-progress" },
      bar({ role: "img", "aria-label": `Complete: ${formatCount(progress.done)} ${progress.unit}` }, fill(1)),
      h("p", { class: "hv-progress-line" }, h("span", { class: "hv-sub" }, `${formatCount(progress.done)} ${progress.unit} (about ${formatCount(progress.total)} estimated)`)),
    );
  }
  const left = job.status === "completed" ? Math.max(0, progress.total - progress.done) : 0;
  if (left > 0) {
    return h(
      "div",
      { class: "hv-progress" },
      bar(
        { class: "hv-progress-bar hv-progress-bar--split", role: "img", "aria-label": `Finished: ${formatCount(progress.done)} ${progress.unit} fetched, ${formatCount(left)} couldn't be fetched` },
        fill(progress.fraction),
        fill(1 - progress.fraction, "hv-progress-left"),
      ),
      h("p", { class: "hv-progress-line" }, h("span", { class: "hv-sub" }, `${formatCount(progress.done)} fetched · ${formatCount(left)} couldn't be fetched`)),
    );
  }
  return h(
    "div",
    { class: "hv-progress" },
    bar(
      {
        role: "progressbar",
        "aria-label": "Backfill progress",
        "aria-valuemin": 0,
        "aria-valuemax": 100,
        "aria-valuenow": percent,
        "aria-valuetext": `${percent}%, ${formatCount(progress.done)} of ${formatCount(progress.total)} ${progress.unit}`,
      },
      fill(progress.fraction),
    ),
    h(
      "p",
      { class: "hv-progress-line" },
      !estimate && h("span", { class: "hv-num" }, `${percent}%`),
      h(
        "span",
        { class: "hv-sub" },
        `${formatCount(progress.done)} of ${estimate ? "~" : ""}${formatCount(progress.total)} ${progress.unit}`,
        progress.ratePerS ? ` · ${formatCount(Math.round(progress.ratePerS))}/s` : "",
        progress.etaSeconds !== null ? ` · about ${formatSeconds(progress.etaSeconds)} left` : "",
      ),
    ),
  );
}

/**
 * A job's progress as stats and a picture: a bar for done against total,
 * its stage, records seen and written, rate and time left, and a sparkline
 * of progress while the sheet's been open.
 */
export function jobStats(job: Pick<Job, "status" | "type" | "input">, summary: JobProgress, history: ProgressPoint[]): HTMLElement {
  const { processed, total, unit } = summary;
  // A running job against an estimate stops short of full: it isn't done until it says so.
  const cap = job.status !== "completed" && (summary.totalIsEstimate === true || runByExecutor(job)) ? 0.99 : 1;
  const fraction = processed !== null && total ? Math.min(cap, processed / total) : null;
  const running = job.status === "running";
  const eta = !running ? null : (summary.etaS ?? (summary.ratePerS && processed !== null && total ? (total - processed) / summary.ratePerS : null));
  const records = recordsLine(summary);
  const estimate = summary.totalIsEstimate === true || runByExecutor(job);
  const left = !estimate && job.status === "completed" && processed !== null && total ? Math.max(0, total - processed) : 0;
  const stage = summary.stage && badge(stageLabel(summary.stage), "accent");
  let picture: HTMLElement | null = null;
  if (estimate && job.status === "completed" && processed !== null) {
    picture = h(
      "div",
      { class: "hv-progress" },
      bar({ role: "img", "aria-label": `Complete: ${formatCount(processed)} ${unit}` }, fill(1)),
      h("p", { class: "hv-progress-line" }, h("span", { class: "hv-sub" }, `${formatCount(processed)} ${unit}${total ? ` (about ${formatCount(total)} estimated)` : ""}`)),
    );
  } else if (left > 0) {
    const repos = unit === "repos";
    picture = h(
      "div",
      { class: "hv-progress" },
      bar(
        { class: "hv-progress-bar hv-progress-bar--split", role: "img", "aria-label": `Finished: ${formatCount(processed!)} ${unit} done, ${formatCount(left)} couldn't be done` },
        fill(fraction!),
        fill(1 - fraction!, "hv-progress-left"),
      ),
      h(
        "p",
        { class: "hv-progress-line" },
        h("span", { class: "hv-sub" }, `${formatCount(processed!)} ${repos ? "fetched" : "done"} · ${formatCount(left)} ${repos ? "couldn't be fetched" : "couldn't be done"}`),
      ),
    );
  } else if (fraction !== null) {
    picture = h(
      "div",
      { class: "hv-progress" },
      bar(
        {
          role: "progressbar",
          "aria-label": "Progress",
          "aria-valuemin": 0,
          "aria-valuemax": 100,
          "aria-valuenow": Math.floor(fraction * 100),
          "aria-valuetext": `${formatCount(processed!)} of ${estimate ? "about " : ""}${formatCount(total!)} ${unit}`,
        },
        fill(fraction),
      ),
      h(
        "p",
        { class: "hv-progress-line" },
        // Against an estimate a share means little, and can pass 100%.
        !estimate && h("span", { class: "hv-num" }, `${Math.floor(fraction * 100)}%`),
        h("span", { class: "hv-sub" }, `${formatCount(processed!)} of ${estimate ? "~" : ""}${formatCount(total!)} ${unit}`),
        stage,
      ),
    );
  } else if (stage) {
    picture = h("p", null, stage);
  }
  return h(
    "section",
    { class: "hv-section hv-job-stats", "aria-label": "Progress" },
    picture,
    h(
      "dl",
      { class: "hv-stats hv-stats--tiles" },
      fraction === null && processed !== null && stat(unit, formatCount(processed)),
      records && stat("records", records),
      job.status !== "completed" && stat("rate", summary.ratePerS !== null ? rateText(summary.ratePerS) : "—"),
      job.status !== "completed" && stat("time left", eta !== null && eta >= 0 ? formatSeconds(Math.round(eta)) : "—"),
    ),
    history.length > 1 && sparkline(history, unit),
  );
}

/** Progress over time, as a line, with what it says in words. */
export function sparkline(points: ProgressPoint[], unit: string): HTMLElement {
  const w = 240;
  const ht = 40;
  const t0 = points[0]!.at;
  const t1 = points[points.length - 1]!.at;
  const lo = Math.min(...points.map((p) => p.processed));
  const hi = Math.max(...points.map((p) => p.processed));
  const x = (t: number) => (t1 === t0 ? 0 : ((t - t0) / (t1 - t0)) * w);
  const y = (v: number) => (hi === lo ? ht / 2 : ht - ((v - lo) / (hi - lo)) * ht);
  const gained = points[points.length - 1]!.processed - points[0]!.processed;
  const seconds = Math.max(1, Math.round((t1 - t0) / 1000));
  return h(
    "figure",
    { class: "hv-sparkline" },
    svg(
      "svg",
      { viewBox: `0 0 ${w} ${ht}`, width: w, height: ht, role: "img", "aria-label": `${formatCount(gained)} ${unit} in the last ${formatSeconds(seconds)}` },
      svg("polyline", { fill: "none", stroke: "currentColor", "stroke-width": "1.5", points: points.map((p) => `${x(p.at).toFixed(1)},${y(p.processed).toFixed(1)}`).join(" ") }),
    ),
    h("figcaption", { class: "hv-sub" }, `${gained >= 0 ? "+" : "−"}${formatCount(Math.abs(gained))} ${unit} in ${formatSeconds(seconds)}`),
  );
}
