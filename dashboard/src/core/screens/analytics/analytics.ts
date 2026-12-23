import { stackedTable } from "../../dom/bits";
import type { IngestMetric, Series, Totals } from "../../data/types";
import { emptyState, h, redraw, skeleton, stat } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { failed, resource, type Loaded, type Resource } from "../../dom/resource";
import { formatCompact, formatCount, formatMs } from "../../format";
import { corePaths } from "../../routes";
import { onInstance } from "../../shell/instanceFrame";
import { stackedBars, topList, type StackKey } from "../../ui/bars";
import { listing } from "../../ui/listing";
import { applyList, type FilterDef } from "@happyview/design-system/behaviors";
import {
  byCollection,
  byDay,
  countedFromStart,
  coverage,
  dayChartWindow,
  failing,
  INGEST_SORTS,
  ingestDays,
  ORIGINS,
  RANGES,
  rangeWindows,
  REQUEST_KINDS,
  seriesTotal,
  topBy,
  versus,
  type RangeKey,
} from "./analyticsFigures";

type Ingest = { enabled: boolean; rows: IngestMetric[] };

/**
 * Metrics › Analytics: one range for the page; a headline row that says how
 * requests and records moved against the range before; requests by kind and
 * records by origin over time; then the collections that ingest most, hold
 * most, run slowest, and fail, each a link to its lexicon. Every ingest row
 * stays one click away under "All collections". The counters reach back as
 * far as the plan keeps them, and the page says so rather than drawing an
 * empty past.
 */
onInstance("[data-screen=analytics]", (root, { api, basePath }, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const title = $<HTMLElement>("#analytics-headline");
  const collections = $<HTMLElement>("[data-slot=collections]");
  const panelGrid = $<HTMLElement>("#ingest-filters .hv-filter-grid");
  let range: RangeKey = "24h";
  let run = new AbortController();
  let actions = "";

  const totals = resource(() => api.getTotals(), () => draw(), signal);
  let loads = start();

  function start() {
    run.abort();
    run = new AbortController();
    const mine = run.signal;
    signal.addEventListener("abort", () => run.abort(), { signal: mine });
    const spec = RANGES.find((r) => r.key === range)!;
    const windows = rangeWindows(spec.hours);
    return {
      spec,
      windows,
      requests: resource(() => api.getRequestSeries({ ...windows.current, step: "1h" }), () => draw(), mine),
      requestsBefore: resource(() => api.getRequestSeries({ ...windows.previous, step: "1h" }), () => draw(), mine),
      delivered: resource(() => api.getDeliveredSeries({ ...windows.current, step: "1h" }), () => draw(), mine),
      deliveredBefore: resource(() => api.getDeliveredSeries({ ...windows.previous, step: "1h" }), () => draw(), mine),
      ingest: resource<Ingest>(() => api.listIngestMetrics(spec.window), () => draw(), mine),
    };
  }

  root.querySelector("[data-range]")!.addEventListener(
    "hv-segment-change",
    (event) => {
      range = (event as CustomEvent<{ value: string }>).detail.value as RangeKey;
      loads = start();
      draw();
    },
    { signal },
  );

  const controls = listing(root, "ingest", { sort: "records", descending: true, filters: {} }, () => drawIngest(), signal);

  const link = (nsid: string) =>
    h(
      "a",
      { class: "hv-mono", href: `${basePath}${corePaths.lexicon(nsid)}` },
      nsid.split(".").map((part, i) => h("span", null, i > 0 && ".", i > 0 && h("wbr"), part)),
    );

  const ready = <T>(loaded: Loaded<T>) => (loaded.status === "ready" ? loaded.data : undefined);

  function chart(title: string, series: Series, keys: StackKey[], none: string) {
    const { spec, windows } = loads;
    if (series.points.every((p) => p.total === 0)) return h("div", { class: "hv-bars" }, h("p", { class: "hv-bars-title" }, title), h("p", { class: "hv-sub" }, none));
    if (spec.chartStep === "1h") return stackedBars({ title, points: series.points, keys, from: windows.current.from, to: windows.current.to, step: "1h" });
    const days = dayChartWindow(windows.current.from, windows.current.to);
    const points = byDay(series.points).filter((p) => p.start >= days.from);
    return stackedBars({ title, points, keys, from: days.from, to: days.to, step: "1d", partialLast: true });
  }

  function draw(): void {
    const { spec, windows, requests, requestsBefore, delivered, deliveredBefore, ingest } = loads;
    const span = spec.label;
    title.textContent = `the last ${span}`;
    const reqSeries = ready(requests.get()) ?? undefined;
    const delSeries = ready(delivered.get()) ?? undefined;
    const retention = delSeries?.retentionDays ?? reqSeries?.retentionDays;
    const cover = coverage(retention, spec.hours);
    // Only a window counted from its start is a baseline.
    const prior = (r: Resource<Series | null>) => {
      const state = r.get();
      return cover.compares && state.status === "ready" && countedFromStart(state.data, windows.previous.from) ? seriesTotal(state.data) : undefined;
    };
    const ingestState = ingest.get();
    const metricsOn = ingestState.status === "ready" && ingestState.data.enabled;
    const ingestOnly = ingestDays(retention, spec.hours);
    const ingestSpan = ingestOnly === undefined ? span : ingestOnly === 1 ? "day" : `${ingestOnly} days`;
    const ingestRows = metricsOn ? ingestState.data.rows : [];
    // Failed already counts the timed-out and dead-lettered records that failed.
    const failedCount = ingestRows.reduce((n, r) => n + r.failed, 0);
    const timeouts = ingestRows.reduce((n, r) => n + (r.timeouts ?? 0), 0);
    const deadLettered = ingestRows.reduce((n, r) => n + (r.deadLettered ?? 0), 0);
    // The headline waits for both windows, so its changes don't arrive late and shift the row.
    const headlineReady = [requests, delivered, requestsBefore, deliveredBefore, ingest].every((r) => r.get().status !== "loading");
    const held = totals.get();
    const requestsState = requests.get();
    const deliveredState = delivered.get();
    redraw(
      $("[data-slot=headline]"),
      [
        !headlineReady
          ? skeleton("Loading analytics…", 2)
          : h(
              "dl",
              { class: "hv-stats hv-stats--tiles" },
              reqSeries &&
                stat("XRPC requests", formatCompact(seriesTotal(reqSeries)!), { title: formatCount(seriesTotal(reqSeries)!), delta: versus(seriesTotal(reqSeries), prior(requestsBefore), span) }),
              // Every record handed to ingest from any source: what HappyProto counts as delivered.
              delSeries &&
                stat("Records delivered", formatCompact(seriesTotal(delSeries)!), {
                  title: formatCount(seriesTotal(delSeries)!),
                  delta: versus(seriesTotal(delSeries), prior(deliveredBefore), span),
                }),
              held.status === "ready" &&
                stat("Records held", formatCompact(held.data.records), { title: formatCount(held.data.records), note: `in ${formatCount(held.data.collections)} collections` }),
              metricsOn &&
                stat("Failed records", formatCount(failedCount), {
                  note:
                    [ingestOnly !== undefined && `last ${ingestSpan}`, timeouts > 0 && `${formatCount(timeouts)} timed out`, deadLettered > 0 && `${formatCount(deadLettered)} dead-lettered`]
                      .filter(Boolean)
                      .join(" · ") || undefined,
                }),
            ),
        requestsState.status === "error" && failed("requests", { ...requestsState, title: undefined }, requests.reload),
        deliveredState.status === "error" && failed("records delivered", { ...deliveredState, title: undefined }, delivered.reload),
      ],
    );
    $<HTMLElement>("[data-slot=time]").hidden = !reqSeries && !delSeries;
    redraw($("[data-slot=bars]"), [
      reqSeries && chart("XRPC requests", reqSeries, REQUEST_KINDS, "No requests in this range."),
      delSeries && chart("Records delivered", delSeries, ORIGINS, "No records delivered in this range."),
    ]);
    drawCollections(ingestState, held, ingestSpan, ingest.reload);
  }

  function drawCollections(state: Loaded<Ingest>, held: Loaded<Totals>, span: string, retry: () => void): void {
    const shown = state.status === "ready" && state.data.enabled;
    collections.hidden = !shown;
    redraw(
      $("[data-slot=collections-state]"),
      state.status === "loading"
        ? skeleton("Loading collections…", 4)
        : state.status === "error"
          ? failed("ingest", state, retry)
          : !state.data.enabled &&
            // The ingest breakdowns need the instance's script metrics; with them off there's nothing to show, not "nothing failed".
            h("p", { class: "hv-notice", role: "note" }, "Ingest by collection needs script metrics, which are off on this instance. Turn them on in General."),
    );
    if (!shown) return;
    const rows = byCollection(state.data.rows);
    const heldRows = held.status === "ready" ? (held.data.byCollection ?? []) : [];
    const failingRows = failing(rows).slice(0, 8);
    redraw($("[data-slot=top]"), [
      topList({
        title: `Most ingested, last ${span}`,
        empty: "Nothing ingested in this range.",
        rows: topBy(rows, (r) => r.records, (r) => r.collection).map((r) => ({ label: link(r.collection), value: r.records, note: r.failed > 0 ? `${formatCount(r.failed)} failed` : undefined })),
      }),
      held.status === "loading"
        ? skeleton("Loading records held…", 3)
        : held.status === "error"
          ? failed("records held", { ...held, title: undefined }, totals.reload)
          : topList({
              title: "Most records held",
              empty: "No records held yet.",
              rows: topBy(heldRows, (r) => r.count, (r) => r.collection).map((r) => ({ label: link(r.collection), value: r.count })),
            }),
      topList({
        title: `Slowest to ingest (p95), last ${span}`,
        empty: "No timings in this range.",
        format: formatMs,
        rows: topBy(rows, (r) => r.p95Ms, (r) => r.collection).map((r) => ({ label: link(r.collection), value: r.p95Ms! })),
      }),
      // Only when something failed: a healthy instance doesn't get an empty "failures" box.
      failingRows.length > 0 &&
        topList({
          title: `Failing, last ${span}`,
          empty: "",
          rows: failingRows.map((r) => ({
            label: link(r.collection),
            value: r.failed,
            note: [r.timeouts > 0 && `${formatCount(r.timeouts)} timed out`, r.deadLettered > 0 && `${formatCount(r.deadLettered)} dead-lettered`].filter(Boolean).join(" · ") || undefined,
          })),
        }),
    ]);
    drawIngest();
  }

  const filtersFor = (rows: IngestMetric[]): FilterDef<IngestMetric>[] => [
    { kind: "choice", id: "action", label: "Action", options: [...new Set(rows.map((r) => r.action))].sort().map((a) => ({ value: a, label: a })), get: (r) => r.action },
  ];

  /** Every ingest row, sortable and filterable by action. */
  function drawIngest(): void {
    const state = loads.ingest.get();
    if (state.status !== "ready" || !state.data.enabled) return;
    const rows = state.data.rows;
    const filters = filtersFor(rows);
    const options = (filters[0] as Extract<FilterDef<IngestMetric>, { kind: "choice" }>).options;
    const key = options.map((o) => o.value).join("\n");
    if (key !== actions) {
      actions = key;
      const menu = choiceMenu({ id: "ingest-action", labelledby: "ingest-action-label", value: "", options: [{ value: "", label: "Any" }, ...options], onSelect: () => {} });
      menu.dataset.filter = "action";
      redraw(panelGrid, h("div", { class: "hv-field" }, h("label", { id: "ingest-action-label", class: "hv-field-label" }, "Action"), menu));
      controls.set(controls.get());
    }
    const shown = applyList(rows, controls.get(), INGEST_SORTS, filters, (a, b) => a.collection.localeCompare(b.collection) || a.action.localeCompare(b.action));
    $("[data-slot=count]").textContent = `${shown.length} of ${rows.length}`;
    redraw(
      $("[data-slot=ingest]"),
      shown.length === 0
        ? emptyState("Nothing matches")
        : h(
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
                  ["collection", "action", "records", "per second", "p50", "p95", "script share", "failed"].map((label) => h("th", { scope: "col" }, label)),
                ),
              ),
              h(
                "tbody",
                null,
                shown.map((row) =>
                  h(
                    "tr",
                    null,
                    h("th", { scope: "row", class: "hv-mono" }, h("a", { href: `${basePath}${corePaths.lexicon(row.collection)}` }, row.collection)),
                    h("td", null, row.action),
                    h("td", { class: "hv-num" }, formatCount(row.records)),
                    h("td", { class: "hv-num" }, row.perSecond.toFixed(row.perSecond < 1 ? 2 : 1)),
                    h("td", { class: "hv-num" }, row.p50Ms === null ? "—" : formatMs(row.p50Ms)),
                    h("td", { class: "hv-num" }, row.p95Ms === null ? "—" : formatMs(row.p95Ms)),
                    h("td", { class: "hv-num" }, row.scriptShare === null ? "—" : `${Math.round(row.scriptShare * 100)}%`),
                    h("td", { class: "hv-num" }, formatCount(row.failed)),
                  ),
                ),
              ),
            )),
          ),
    );
  }

  draw();
});
