import type { EventPage, LogEvent } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { button, emptyState, fact, h, redraw, skeleton } from "../../dom/h";
import { host } from "../../dom/host";
import { choiceMenu } from "../../dom/menu";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { failed, resource, type Resource } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { memberNames } from "../../ui/memberName";
import {
  activeEventFilters,
  eventQuery,
  NO_EVENT_FILTERS,
  rangeProblem,
  readEventFilters,
  severityTone,
  validDay,
  WINDOWS,
  writeEventFilters,
  type EventFilters,
} from "../logs/eventQuery";

const PAGE_SIZE = 50;

/**
 * Observability › Events (GET /admin/events), newest first: lexicon
 * changes, record operations, script errors, and admin actions. A row per
 * event, its type as the title and its severity as the badge, with its
 * detail JSON behind a disclosure. Search and filters run on the instance
 * and live in the address: a search on the subject, any mix of severities
 * and categories, and a time window. A window is measured from when the
 * filters were set, so paging doesn't drift.
 */
export function eventsPanel(panel: HTMLElement, { api }: CoreInstance, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const search = $<HTMLInputElement>("#event-search");
  const toggle = $<HTMLButtonElement>("[data-action=filters]");
  const form = $<HTMLFormElement>("#event-filters");
  const clearButton = $<HTMLButtonElement>("[data-action=clear]");
  const apply = $<HTMLButtonElement>("[data-action=apply]");
  const slot = $<HTMLElement>("[data-slot=events]");
  const nameOf = memberNames(api, signal);

  let filters = readEventFilters(new URLSearchParams(window.location.search));
  let draft = filters;
  let now = Date.now();
  let paging: Paging = firstPage();
  let run: AbortController | undefined;
  let page: Resource<EventPage>;

  const load = () => {
    run?.abort();
    run = new AbortController();
    signal.addEventListener("abort", () => run?.abort(), { signal: run.signal });
    const cursor = currentCursor(paging);
    const at = now;
    const asked = filters;
    page = resource(() => api.listEvents({ ...eventQuery(asked, at), cursor, limit: PAGE_SIZE }), () => draw(), run.signal);
  };

  const go = (next: EventFilters) => {
    const query = writeEventFilters(next, new URLSearchParams(window.location.search)).toString();
    host().navigate(`${window.location.pathname}${query ? `?${query}` : ""}`, { replace: true });
    const read = readEventFilters(new URLSearchParams(window.location.search));
    if (writeEventFilters(read).toString() === writeEventFilters(filters).toString()) return;
    filters = read;
    draft = read;
    now = Date.now();
    paging = firstPage();
    search.value = filters.q;
    load();
    drawForm();
    draw();
  };
  const clear = () => {
    search.value = "";
    go(NO_EVENT_FILTERS);
  };

  $("[data-search]").addEventListener(
    "submit",
    (event) => {
      event.preventDefault();
      go({ ...filters, q: search.value });
    },
    { signal },
  );
  search.addEventListener("blur", () => search.value.trim() !== filters.q && go({ ...filters, q: search.value }), { signal });
  toggle.addEventListener(
    "click",
    () => {
      form.hidden = !form.hidden;
      toggle.setAttribute("aria-expanded", String(!form.hidden));
    },
    { signal },
  );
  form.addEventListener(
    "change",
    (event) => {
      const input = event.target as HTMLInputElement;
      if (input.type !== "checkbox") return;
      const field = input.name as "severity" | "category";
      draft = { ...draft, [field]: input.checked ? [...draft[field], input.value] : draft[field].filter((v) => v !== input.value) };
    },
    { signal },
  );
  form.addEventListener(
    "input",
    (event) => {
      const input = event.target as HTMLInputElement;
      if (input.type !== "date") return;
      draft = { ...draft, [input.name]: input.value };
      drawProblem();
    },
    { signal },
  );
  form.addEventListener(
    "submit",
    (event) => {
      event.preventDefault();
      if (!rangeProblem(draft)) go({ ...draft, q: filters.q });
    },
    { signal },
  );
  clearButton.addEventListener("click", clear, { signal });

  function drawProblem(): void {
    const problem = rangeProblem(draft);
    const line = $<HTMLElement>("[data-slot=problem]");
    line.textContent = problem ?? "";
    line.hidden = !problem;
    apply.disabled = Boolean(problem);
  }

  function drawForm(): void {
    for (const box of form.querySelectorAll<HTMLInputElement>("input[type=checkbox]")) box.checked = draft[box.name as "severity" | "category"].includes(box.value);
    redraw(
      $("[data-slot=when]"),
      choiceMenu({
        id: "event-when",
        labelledby: "event-when-label",
        value: draft.when,
        options: [{ value: "", label: "Any time" }, ...WINDOWS.map((w) => ({ value: w.id, label: w.label })), { value: "custom", label: "Between dates" }],
        onSelect: (when) => {
          draft = { ...draft, when };
          $<HTMLElement>("[data-slot=dates]").hidden = draft.when !== "custom";
          drawProblem();
        },
      }),
    );
    $<HTMLElement>("[data-slot=dates]").hidden = draft.when !== "custom";
    $<HTMLInputElement>("#event-from").value = draft.from;
    $<HTMLInputElement>("#event-to").value = draft.to;
    clearButton.hidden = activeEventFilters(filters) === 0;
    drawProblem();
  }

  const row = (event: LogEvent) => {
    const hasDetail = event.detail !== null && typeof event.detail === "object" && Object.keys(event.detail as object).length > 0;
    return h(
      "li",
      null,
      h(
        "article",
        { class: "hv-row" },
        h(
          "div",
          { class: "hv-row-main" },
          h("div", { class: "hv-row-head" }, h("h2", { class: "hv-row-title" }, event.type), badge(event.severity, severityTone(event.severity))),
          h(
            "dl",
            { class: "hv-facts" },
            fact("at", stacked(event.createdAt)),
            fact("subject", event.subject ?? h("span", { class: "hv-muted" }, "none")),
            fact("actor", event.actorDid ? nameOf(event.actorDid) : h("span", { class: "hv-muted" }, "the instance")),
          ),
          hasDetail && h("details", { class: "hv-disclosure" }, h("summary", null, "detail"), codeView(JSON.stringify(event.detail, null, 2), "Detail")),
        ),
      ),
    );
  };

  function draw(): void {
    const state = page.get();
    const active = activeEventFilters(filters);
    const panelCount = active - (filters.q ? 1 : 0);
    toggle.toggleAttribute("data-active", panelCount > 0);
    toggle.querySelector(".hv-button-body > span:last-child")!.textContent = panelCount > 0 ? `Filters (${panelCount})` : "Filters";
    $("[data-slot=count]").textContent =
      state.status === "ready" && active
        ? `${state.data.events.length === 1 ? "1 match" : `${state.data.events.length} matches`} on this page · newest first`
        : state.status !== "ready" && active
          ? "Filtering…"
          : "Newest first";
    // A hand-edited date that isn't a day is left out, and said so.
    const query = new URLSearchParams(window.location.search);
    const ignored = (["from", "to"] as const)
      .map((k) => query.get(k) ?? "")
      .filter((raw) => raw && !validDay(raw))
      .map((raw) => raw.slice(0, 40));
    const notice = $<HTMLElement>("[data-slot=ignored]");
    notice.hidden = ignored.length === 0;
    notice.textContent = ignored.length === 1 ? `"${ignored[0]}" isn't a date, so it's left out.` : `${ignored.map((d) => `"${d}"`).join(" and ")} aren't dates, so they're left out.`;
    if (state.status === "loading") return redraw(slot, skeleton("Loading events…"));
    if (state.status === "error") return redraw(slot, failed("events", state, page.reload));
    const { events, cursor } = state.data;
    redraw(
      slot,
      events.length === 0
        ? active
          ? h(
              "div",
              { class: "hv-state hv-state--empty" },
              h("h2", { class: "hv-state-title" }, "No events match"),
              h("div", { class: "hv-state-action" }, button({ onclick: clear }, "Clear filters")),
            )
          : emptyState("No events yet")
        : [
            h("ul", { class: "hv-rows", "aria-label": "Events" }, events.map(row)),
            pager({
              label: "Event pages",
              index: pageIndex(paging),
              pageSize: PAGE_SIZE,
              shown: events.length,
              hasNext: Boolean(cursor),
              onPrevious: () => {
                paging = previousPage(paging);
                load();
                draw();
              },
              onNext: () => {
                if (!cursor) return;
                paging = nextPage(paging, cursor);
                load();
                draw();
              },
            }),
          ],
    );
  }

  search.value = filters.q;
  form.hidden = activeEventFilters(filters) - (filters.q ? 1 : 0) === 0;
  toggle.setAttribute("aria-expanded", String(!form.hidden));
  load();
  drawForm();
  draw();
}
