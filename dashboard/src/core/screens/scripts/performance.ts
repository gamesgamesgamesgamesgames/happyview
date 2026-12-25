import { icon, openDialog } from "@happyview/design-system/behaviors";
import { badge, stackedTable } from "../../dom/bits";
import type { MetricsWindow, ScriptMetric, ScriptSeries } from "../../data/types";
import { emptyState, h, redraw, skeleton, stat } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { pending, resource, type Resource } from "../../dom/resource";
import { formatBytes, formatCount, formatMs } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { stackedBars, type StackKey } from "../../ui/bars";
import { runTimeChart } from "../../ui/runTime";
import {
  DEFAULT_METRIC_SORT,
  errorCount,
  failureBreakdown,
  kindLabel,
  METRIC_COLUMNS,
  nextMetricSort,
  retentionNote,
  runBreakdown,
  shareText,
  sortMetrics,
  STEP_FOR,
  timeoutCount,
  WINDOW_TEXT,
  WINDOWS,
  type MetricSort,
} from "./metrics";

const ms = (value: number | null) => (value === null ? "—" : formatMs(value));
const bytes = (value: number | null) => (value === null ? "—" : formatBytes(value));
const RUN_KEYS: StackKey[] = [
  { key: "ok", label: "OK", colour: 1 },
  { key: "errors", label: "Errors", colour: 4 },
  { key: "timeouts", label: "Timeouts", colour: 6 },
];

function failures(n: number, title?: string): HTMLTableCellElement {
  return h("td", { class: n ? "hv-num hv-danger-text" : "hv-num", title }, formatCount(n));
}

/** Every script's runs over a window (GET /admin/metrics/scripts), busiest first and sorted by any column; a row opens its series. */
export function performancePanel(panel: HTMLElement, root: HTMLElement, { api, basePath }: CoreInstance, signal: AbortSignal): void {
  const windowSlot = panel.querySelector<HTMLElement>("[data-slot=window]")!;
  const slot = panel.querySelector<HTMLElement>("[data-slot=list]")!;
  const sheet = root.querySelector<HTMLDialogElement>("#script-metrics")!;
  const sheetBody = sheet.querySelector<HTMLElement>("[data-slot=body]")!;
  let range: MetricsWindow = "24h";
  let sort: MetricSort = DEFAULT_METRIC_SORT;
  let metrics: Resource<Awaited<ReturnType<typeof api.listScriptMetrics>>>;
  let run: AbortController | null = null;
  let detail: { trigger: string; series: Resource<ScriptSeries | null>; run: AbortController } | null = null;

  const load = () => {
    run?.abort();
    const mine = (run = new AbortController());
    signal.addEventListener("abort", () => mine.abort(), { signal: mine.signal });
    metrics = resource(() => api.listScriptMetrics(range), draw, mine.signal);
    draw();
    if (detail && sheet.open) show(detail.trigger);
  };

  function show(trigger: string, opener?: HTMLElement) {
    detail?.run.abort();
    const mine = new AbortController();
    signal.addEventListener("abort", () => mine.abort(), { signal: mine.signal });
    detail = { trigger, run: mine, series: resource(() => api.getScriptSeries(trigger, range, STEP_FOR[range]), drawSheet, mine.signal) };
    sheet.querySelector(".hv-dialog-title")!.textContent = trigger;
    drawSheet();
    if (!sheet.open) openDialog(sheet, opener);
  }
  sheet.addEventListener("hv-dialog-close", () => detail?.run.abort(), { signal });

  function drawSheet() {
    if (!detail) return;
    const loaded = detail.series.get();
    const open = h("a", { href: `${basePath}${corePaths.script(detail.trigger)}` }, "Open script");
    redraw(sheetBody, [
      h("p", { class: "hv-muted" }, `Over ${WINDOW_TEXT[range]}. `, open),
      loaded.status === "loading"
        ? skeleton("Loading the script's runs…", 4)
        : loaded.status === "error"
          ? pending(loaded, "the script's runs", detail.series.reload)
          : loaded.data === null
            ? h("p", null, `This script hasn't run in ${WINDOW_TEXT[range]}.`)
            : seriesBody(loaded.data),
    ]);
  }

  function seriesBody(series: ScriptSeries) {
    const errors = errorCount(series.outcomes);
    const timeouts = timeoutCount(series.outcomes);
    const note = retentionNote(range, series.retentionDays);
    const { segments, scriptShare } = runBreakdown(series.stages);
    const side = (which: "script" | "platform") => segments.filter((s) => s.side === which);
    const points = series.points
      .filter((p) => p.runs > 0)
      .map((p) => {
        const e = errorCount(p.outcomes);
        const t = timeoutCount(p.outcomes);
        return { start: p.start, total: p.runs, by: { ok: p.runs - e - t, errors: e, timeouts: t } };
      });
    const from = series.points[0]?.start;
    const last = series.points.at(-1)?.start;
    return [
      h(
        "p",
        { class: "hv-inline" },
        badge(kindLabel(series.kind)),
        series.layers.map((layer) => badge(layer === "project" ? "Project file" : "Dashboard")),
      ),
      note && h("p", { class: "hv-muted" }, note),
      h(
        "dl",
        { class: "hv-stats" },
        stat("Runs", formatCount(series.runs)),
        stat("p50", ms(series.wallMs.p50)),
        stat("p95", ms(series.wallMs.p95)),
        stat("Max", ms(series.wallMs.max)),
      ),
      h(
        "dl",
        { class: "hv-stats" },
        stat("Errors", h("span", { class: errors ? "hv-danger-text" : undefined }, formatCount(errors)), { title: failureBreakdown(series.outcomes) || undefined }),
        stat("Timeouts", h("span", { class: timeouts ? "hv-danger-text" : undefined }, formatCount(timeouts))),
        stat("Memory peak", bytes(series.memoryPeak.max), { title: series.memoryPeak.mean === null ? undefined : `Mean ${formatBytes(series.memoryPeak.mean)}` }),
        stat("Instructions per run", series.instructionsMean === null ? "—" : formatCount(Math.round(series.instructionsMean)), {
          title: series.instructionsMean === null ? "This script's interpreter doesn't count instructions." : undefined,
        }),
      ),
      segments.length > 0 &&
        h(
          "section",
          { class: "hv-stack", "aria-labelledby": "script-metrics-time" },
          h("h3", { id: "script-metrics-time", class: "hv-section-title" }, "Where a run's time goes"),
          scriptShare !== null && h("p", null, `Script ${shareText(scriptShare)}, platform ${shareText(1 - scriptShare)}. Each part is a mean over the runs that reached it.`),
          h(
            "div",
            { class: "hv-share-bar", role: "img", "aria-label": segments.map((s) => `${s.label} ${formatMs(s.ms)}`).join(", ") },
            segments.map((s) => h("span", { class: `hv-share-seg hv-share-seg--${s.side}`, style: { "flex-grow": String(s.share) }, title: `${s.label}: ${formatMs(s.ms)} (${shareText(s.share)})` })),
          ),
          h(
            "table",
            { class: "hv-table" },
            h("caption", { class: "hv-visually-hidden" }, "Mean time in each part of a run"),
            h("thead", null, h("tr", null, ["part", "side", "mean", "share"].map((c) => h("th", { scope: "col" }, c)))),
            h(
              "tbody",
              null,
              [...side("script"), ...side("platform")].map((s) =>
                h(
                  "tr",
                  null,
                  h("th", { scope: "row" }, h("span", { class: `hv-share-key hv-share-seg--${s.side}`, "aria-hidden": "true" }), s.label),
                  h("td", null, s.side),
                  h("td", { class: "hv-num" }, formatMs(s.ms)),
                  h("td", { class: "hv-num" }, shareText(s.share)),
                ),
              ),
            ),
          ),
          series.hostImports.length > 0 &&
            h(
              "table",
              { class: "hv-table" },
              h("caption", { class: "hv-visually-hidden" }, "Host calls"),
              h("thead", null, h("tr", null, ["host call", "calls", "mean"].map((c) => h("th", { scope: "col" }, c)))),
              h(
                "tbody",
                null,
                series.hostImports.map((i) => h("tr", null, h("th", { scope: "row", class: "hv-mono" }, i.name), h("td", { class: "hv-num" }, formatCount(i.calls)), h("td", { class: "hv-num" }, formatMs(i.meanMs)))),
              ),
            ),
        ),
      from && last && stackedBars({ title: "Runs", points, keys: RUN_KEYS, from, to: new Date(Date.parse(last) + 1).toISOString(), step: series.step }),
      from && last && runTimeChart({ points: series.points.filter((p) => p.runs > 0), from, to: new Date(Date.parse(last) + 1).toISOString(), step: series.step }),
    ];
  }

  function row(script: ScriptMetric) {
    const errors = errorCount(script.outcomes);
    const timeouts = timeoutCount(script.outcomes);
    const code = script.guestMeanMs;
    const host = script.hostMeanMs;
    return h(
      "tr",
      null,
      h(
        "th",
        { scope: "row", class: "hv-mono" },
        h("button", { type: "button", class: "hv-link-button hv-break", "data-keep": `metrics-${script.trigger}`, onclick: (event) => show(script.trigger, event.currentTarget as HTMLElement) }, script.trigger),
      ),
      h("td", null, kindLabel(script.kind)),
      h("td", null, script.layer === "project" ? "Project file" : "Dashboard"),
      h("td", { class: "hv-num" }, formatCount(script.runs)),
      h("td", { class: "hv-num" }, ms(script.p50Ms)),
      h("td", { class: "hv-num" }, ms(script.p95Ms)),
      h("td", { class: "hv-num" }, ms(script.maxMs)),
      failures(errors, failureBreakdown(script.outcomes) || undefined),
      failures(timeouts),
      h("td", { class: "hv-num" }, bytes(script.peakMemoryBytes)),
      h("td", { class: "hv-num", title: "Mean time in the script's own code, then in the host calls it made" }, code === null && host === null ? "—" : `${ms(code)} · ${ms(host)}`),
    );
  }

  function draw(): void {
    redraw(
      windowSlot,
      choiceMenu({
        id: "script-window",
        fill: false,
        value: range,
        label: `Last ${range}`,
        options: WINDOWS.map((w) => ({ value: w, label: `Last ${w}` })),
        onSelect: (value) => {
          range = value as MetricsWindow;
          load();
        },
      }),
    );
    const loaded = metrics.get();
    if (loaded.status !== "ready") {
      redraw(slot, loaded.status === "loading" ? skeleton("Loading performance…") : pending(loaded, "performance", metrics.reload));
      return;
    }
    const { enabled, scripts } = loaded.data;
    redraw(
      slot,
      scripts.length === 0
        ? emptyState(
            enabled ? `No runs in the last ${range}` : "Script metrics are off",
            !enabled && h("p", null, "Turn on the instance's script_metrics_enabled setting to record runs."),
          )
        : [
            !enabled && h("p", { class: "hv-stale", role: "status" }, "Script metrics are off. These are the runs recorded before."),
            h(
              "div",
              { class: "hv-table-wrap" },
              stackedTable(
                h(
                  "table",
                  { class: "hv-table" },
                  h(
                    "thead",
                    null,
                    h(
                      "tr",
                      null,
                      METRIC_COLUMNS.map((column) => {
                        const active = sort.key === column.key;
                        return h(
                          "th",
                          { scope: "col", class: column.numeric ? "hv-num" : undefined, "aria-sort": active ? (sort.desc ? "descending" : "ascending") : undefined },
                          h(
                            "button",
                            {
                              type: "button",
                              class: "hv-sort-button",
                              "data-keep": `metrics-sort-${column.key}`,
                              title: column.key === "code" ? "Sorts by the time in the script's own code" : undefined,
                              onclick: () => {
                                sort = nextMetricSort(sort, column.key);
                                draw();
                              },
                            },
                            column.label,
                            icon({ grid: 24, name: !active ? "sort" : sort.desc ? "sort-down" : "sort-up" }),
                          ),
                        );
                      }),
                    ),
                  ),
                  h("tbody", null, sortMetrics(scripts, sort).map(row)),
                ),
              ),
            ),
          ],
    );
  }
  load();
  const asked = new URLSearchParams(location.search).get("trigger");
  if (asked) show(asked);
}
