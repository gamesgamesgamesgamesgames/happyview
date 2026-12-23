import { stackedTable } from "../../dom/bits";
import type { MetricsWindow } from "../../data/types";
import { emptyState, h, redraw, skeleton } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { pending, resource, type Resource } from "../../dom/resource";
import { formatBytes, formatCount, formatMs } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";

const WINDOWS: MetricsWindow[] = ["1h", "24h", "7d", "30d"];
const ms = (value: number | null) => (value === null ? "—" : formatMs(value));

/** Every script's runs over a window (GET /admin/metrics/scripts), busiest first. */
export function performancePanel(panel: HTMLElement, _root: HTMLElement, { api, basePath }: CoreInstance, signal: AbortSignal): void {
  const windowSlot = panel.querySelector<HTMLElement>("[data-slot=window]")!;
  const slot = panel.querySelector<HTMLElement>("[data-slot=list]")!;
  let range: MetricsWindow = "24h";
  let metrics: Resource<Awaited<ReturnType<typeof api.listScriptMetrics>>>;
  let run: AbortController | null = null;

  const load = () => {
    run?.abort();
    const mine = (run = new AbortController());
    signal.addEventListener("abort", () => mine.abort(), { signal: mine.signal });
    metrics = resource(() => api.listScriptMetrics(range), draw, mine.signal);
    draw();
  };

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
              stackedTable(h(
                "table",
                { class: "hv-table" },
                h(
                  "thead",
                  null,
                  h(
                    "tr",
                    null,
                    ["script", "runs", "failures", "p50", "p95", "max", "peak memory"].map((column) => h("th", { scope: "col" }, column)),
                  ),
                ),
                h(
                  "tbody",
                  null,
                  scripts.map((row) =>
                    h(
                      "tr",
                      null,
                      h("th", { scope: "row", class: "hv-mono" }, h("a", { href: `${basePath}${corePaths.script(row.trigger)}` }, row.trigger)),
                      h("td", { class: "hv-num" }, formatCount(row.runs)),
                      h("td", { class: row.failures ? "hv-num hv-danger-text" : "hv-num" }, formatCount(row.failures)),
                      h("td", { class: "hv-num" }, ms(row.p50Ms)),
                      h("td", { class: "hv-num" }, ms(row.p95Ms)),
                      h("td", { class: "hv-num" }, ms(row.maxMs)),
                      h("td", { class: "hv-num" }, row.peakMemoryBytes === null ? "—" : formatBytes(row.peakMemoryBytes)),
                    ),
                  ),
                ),
              )),
            ),
          ],
    );
  }
  load();
}
