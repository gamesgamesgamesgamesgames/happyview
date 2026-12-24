import { badge, settingRow, stackedTable, timestamp } from "../../dom/bits";
import { h, redraw, skeleton } from "../../dom/h";
import { failed, resource, staleNotice } from "../../dom/resource";
import { formatCount, formatDuration } from "../../format";
import type { CoreInstance } from "../../shell/instance";
import { addSample, liveChart, type LiveSample } from "../../ui/liveChart";
import { workerRows } from "./health";

/** How long, in words, from milliseconds. */
const since = (ms: number) => formatDuration(Math.max(0, ms));
const muted = (text: string) => h("span", { class: "hv-muted" }, text);

/**
 * Observability › Jetstream (GET /admin/jetstream/status): the live
 * consumer, read again every 5 seconds while the tab is open and the read
 * works; one that fails stops the reads, says so, and offers to try again. The
 * charts are what this page has read: the instance keeps no history.
 */
export function jetstreamPanel(panel: HTMLElement, { api }: CoreInstance, signal: AbortSignal): void {
  let lag: LiveSample[] = [];
  let queued: LiveSample[] = [];
  let seen: unknown;
  const status = resource(() => api.getJetstreamStatus(), () => draw(), signal);
  const timer = setInterval(() => {
    const now = status.get();
    if (!document.hidden && now.status === "ready" && !now.stale) status.reload();
  }, 5000);
  signal.addEventListener("abort", () => clearInterval(timer));

  function draw(): void {
    const state = status.get();
    if (state.status === "loading") return redraw(panel, skeleton("Loading Jetstream…", 4));
    if (state.status === "error") return redraw(panel, failed("the Jetstream status", state, status.reload));
    const js = state.data;
    if (js !== seen) {
      seen = js;
      lag = addSample(lag, { at: js.nowMs, value: js.lagMs });
      queued = addSample(queued, { at: js.nowMs, value: js.workerQueueDepths.reduce((n, d) => n + d, 0) });
    }
    const workers = workerRows(js);
    redraw(
      panel,
      h(
        "div",
        { class: "hv-stack" },
        staleNotice(state, status.reload),
        h(
          "section",
          { class: "hv-section", "aria-labelledby": "js-heading" },
          h("h2", { id: "js-heading", class: "hv-section-title" }, "consumer"),
          settingRow("Connection", [badge(js.connected ? "connected" : "disconnected", js.connected ? "success" : "danger")]),
          settingRow("Host", [js.host ? h("span", { class: "hv-mono" }, js.host) : muted("none yet")]),
          settingRow("Protocol", [js.protocol ? (js.protocol === "v2" ? "v2 (subscribeEvents)" : "v1 (/subscribe)") : muted("not connected yet")]),
          settingRow("Compression", [js.compression ? `zstd${js.dictionaryId !== null ? `, dictionary ${js.dictionaryId}` : ""}` : "off"]),
          settingRow(
            "Applied up to",
            [js.appliedTimeUs !== null ? timestamp(new Date(js.appliedTimeUs / 1000).toISOString()) : muted("nothing yet")],
            js.appliedSeq !== null ? [`seq ${formatCount(js.appliedSeq)}`] : undefined,
          ),
          settingRow("Lag", [js.lagMs !== null ? since(js.lagMs) : muted("unknown")]),
        ),
        h(
          "section",
          { class: "hv-section", "aria-labelledby": "live-heading" },
          h("h2", { id: "live-heading", class: "hv-section-title" }, "since you opened this page"),
          h("p", { class: "hv-sub" }, "Read every 5 seconds while this tab is open. The instance keeps no history of these, so they start empty."),
          h(
            "div",
            { class: "hv-live-charts" },
            liveChart({ title: "Lag", samples: lag, format: since, now: js.nowMs }),
            workers.length > 0 && liveChart({ title: "Events queued, all workers", samples: queued, format: (n) => formatCount(Math.round(n)), now: js.nowMs }),
          ),
        ),
        workers.length > 0 &&
          h(
            "section",
            { class: "hv-section", "aria-labelledby": "workers-heading" },
            h("h2", { id: "workers-heading", class: "hv-section-title" }, "workers"),
            h(
              "div",
              { class: "hv-table-wrap" },
              stackedTable(h(
                "table",
                { class: "hv-table" },
                h("thead", null, h("tr", null, h("th", { scope: "col" }, "worker"), h("th", { scope: "col" }, "queued"), h("th", { scope: "col" }, "on its event for"))),
                h(
                  "tbody",
                  null,
                  workers.map((w) =>
                    h(
                      "tr",
                      null,
                      h("td", { class: "hv-num" }, String(w.worker)),
                      h("td", { class: "hv-num" }, formatCount(w.queued)),
                      h("td", { class: w.stuck ? "hv-num hv-warning-text" : "hv-num" }, w.busyMs === null ? muted("idle") : since(w.busyMs), w.stuck && " (retrying)"),
                    ),
                  ),
                ),
              )),
            ),
          ),
      ),
    );
  }
  draw();
}
