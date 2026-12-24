import type { LexiconQuery } from "../../data/api";
import type { LexiconSummary, ScriptSummary } from "../../data/types";
import { cloneFrom } from "../../dom/bits";
import { button, emptyState, h, redraw, skeleton } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { loadMore, pagedList } from "../../dom/paged";
import { pending, resource, type Resource } from "../../dom/resource";
import { onInstance } from "../../shell/instanceFrame";
import { listing } from "../../ui/listing";
import { applyList } from "@happyview/design-system/behaviors";
import { handles } from "../../ui/memberName";
import { lexiconCard, lexiconRow } from "./parts";
import { filterLexicons, LEXICON_PAGE, LEXICON_SORTS, lexiconFilters, lexiconQuery, SERVER_SORTS, SERVER_TYPES } from "./rules";

type View = "compact" | "cards";
const VIEW_KEY = "hv-lexicon-view";

function storedView(): View {
  try {
    return localStorage.getItem(VIEW_KEY) === "cards" ? "cards" : "compact";
  } catch {
    return "compact";
  }
}

/**
 * Every lexicon on the instance. When it has more than a page of them
 * (HAP-623), the instance searches, filters, and sorts, a page at a time;
 * otherwise the list does it itself, at once.
 */
onInstance("[data-screen=lexicons]", (root, { api, basePath }, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const state = $<HTMLElement>("[data-slot=state]");
  const listed = $<HTMLElement>("[data-slot=listing]");
  const search = $<HTMLInputElement>("[data-hv-search] input");
  const viewSlot = $<HTMLElement>("[data-slot=view]");
  const slot = $<HTMLElement>("[data-slot=list]");
  const moreSlot = $<HTMLElement>("[data-slot=more]");
  const filterPanel = $<HTMLElement>("#lexicon-filters");
  const addHome = $<HTMLElement>("[data-slot=add-home]");
  const add = $<HTMLElement>("[data-add]");
  const icons = { cards: $<HTMLTemplateElement>("template[data-icon=cards]"), rows: $<HTMLTemplateElement>("template[data-icon=rows]") };
  for (const link of add.querySelectorAll<HTMLAnchorElement>("a[role=menuitem]")) {
    link.dataset.path ??= link.getAttribute("href") ?? "";
    link.href = `${basePath}${link.dataset.path}`;
  }
  const handle = handles(api);
  const context = { api, basePath, handle, signal };
  // Development only: a smaller page, to see the paged list on the fixtures.
  const size = (import.meta.env.DEV && Number(new URLSearchParams(location.search).get("lexiconPage"))) || LEXICON_PAGE;
  let query = "";
  let view = storedView();
  let scripts: Resource<ScriptSummary[]> | undefined;
  let typeShape = "";

  const controls = listing(
    root,
    "lexicon",
    { sort: "name", descending: false, filters: {} },
    () => {
      list.ask(lexiconQuery(query, controls.get()));
      draw();
    },
    signal,
  );
  const list = pagedList<LexiconSummary, LexiconQuery>(
    (q) => api.listLexiconPage(q).then(({ lexicons, cursor }) => ({ items: lexicons, cursor })),
    lexiconQuery("", controls.get()),
    draw,
    signal,
    { basePath, key: "lexicons" },
    size,
  );
  search.addEventListener(
    "input",
    () => {
      query = search.value;
      list.ask(lexiconQuery(query, controls.get()));
      draw();
    },
    { signal },
  );

  /** The type filter offers the types loaded, or every type the instance filters on once it pages. */
  const typeChoices = (options: { value: string; label: string }[]) => {
    const shape = JSON.stringify(options);
    if (shape === typeShape) return;
    typeShape = shape;
    const menu = choiceMenu({
      id: "lexicon-filters-type",
      labelledby: "lexicon-filters-type-label",
      options: [{ value: "", label: "Any" }, ...options],
      value: controls.get().filters.type?.choice ?? "",
      onSelect: () => {},
    });
    menu.dataset.filter = "type";
    filterPanel.querySelector("[data-filter=type]")!.replaceWith(menu);
    controls.set(controls.get());
  };

  /** Paged, only what the instance can do is offered: scripts, dates, and counts would filter a page, not the list. */
  const offer = (paged: boolean) => {
    for (const field of filterPanel.querySelectorAll<HTMLElement>("[data-filter]")) {
      const id = field.dataset.filter!;
      field.closest<HTMLElement>(".hv-range, .hv-field")!.hidden = paged && id !== "type" && id !== "source";
    }
    for (const item of root.querySelectorAll<HTMLElement>("#lexicon-sort [role=menuitemradio]")) item.closest("li")!.hidden = paged && !(item.getAttribute("value")! in SERVER_SORTS);
  };

  const clearAll = () => {
    query = "";
    search.value = "";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    controls.set({ ...controls.get(), filters: {} });
    list.ask(lexiconQuery(query, controls.get()));
    draw();
  };

  const toggle = () => {
    const compact = view === "compact";
    const name = compact ? "Show details" : "Hide details";
    return h(
      "button",
      {
        type: "button",
        class: "hv-icon-button hv-icon-button--secondary",
        "aria-label": name,
        "data-tooltip": name,
        "data-keep": "lexicon-view",
        onclick: () => {
          view = compact ? "cards" : "compact";
          try {
            localStorage.setItem(VIEW_KEY, view);
          } catch {
            // A convenience only.
          }
          draw();
        },
      },
      cloneFrom(compact ? icons.cards : icons.rows),
    );
  };

  function draw(): void {
    const loaded = list.get();
    const paged = list.paged();
    const all = loaded.status === "ready" ? loaded.data : [];
    const types = paged ? SERVER_TYPES : [...new Set(all.map((l) => l.type))].sort();
    const filters = paged ? lexiconFilters(types).filter((f) => f.id === "type" || f.id === "source") : lexiconFilters(types);
    const type = filters.find((f) => f.id === "type");
    if (type?.kind === "choice") typeChoices(type.options);
    offer(paged);
    const failed = loaded.status === "error";
    const empty = list.empty();
    listed.hidden = failed || empty;
    redraw(
      state,
      failed ? pending(loaded, "lexicons", list.reload) : empty && emptyState("No lexicons yet", h("p", null, "Lexicons decide which records this instance indexes and which endpoints it serves.")),
    );
    // One Add lexicon, in the toolbar or the empty state.
    if (empty) state.firstElementChild!.append(h("div", { class: "hv-state-action" }, add));
    else if (add.parentElement !== addHome) addHome.append(add);
    if (failed || empty) return;
    redraw(viewSlot, toggle());
    const shown = !paged
      ? applyList(filterLexicons(all, { query, type: "all" }), controls.get(), LEXICON_SORTS, filters, (a, b) => a.nsid.localeCompare(b.nsid))
      : controls.get().filters.source?.choice === "here"
        ? all.filter((l) => l.source !== "network" && l.source !== "plugin")
        : all;
    if (view === "cards") scripts ??= resource(() => api.listScripts(), draw, signal, { basePath, key: "scripts" });
    const scriptList = scripts?.get();
    redraw(
      slot,
      loaded.status === "loading"
        ? skeleton("Loading lexicons…")
        : shown.length === 0
          ? h(
              "div",
              { class: "hv-state hv-state--empty" },
              h("h2", { class: "hv-state-title" }, "No lexicons match"),
              h("div", { class: "hv-state-action" }, button({ onclick: clearAll }, "Clear filters")),
            )
          : view === "compact"
            ? h("ul", { class: "hv-rows", "data-wide": "grid", "aria-label": "Lexicons" }, shown.map((lexicon) => h("li", null, lexiconRow(lexicon, context))))
            : h(
                "ul",
                { class: "hv-rows", "aria-label": "Lexicons" },
                shown.map((lexicon) => h("li", null, lexiconCard(lexicon, scriptList?.status === "ready" ? scriptList.data : undefined, context))),
              ),
    );
    redraw(moreSlot, loaded.status === "ready" && loadMore(list, "lexicon-more"));
  }
  draw();
});
