import { confirmAccount } from "../../data/actors";
import { filtersRecords, type IndexedRecord, type LexiconDetail, type RecordPage } from "../../data/types";
import { badge, cloneFrom, stacked } from "../../dom/bits";
import { identity } from "../../dom/controls";
import { button, emptyState, fact, h, redraw, skeleton } from "../../dom/h";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage } from "../../dom/pager";
import { failed, resource, type Resource } from "../../dom/resource";
import { formatCount } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { actorTypeahead } from "../../ui/typeahead";
import type { LexiconDrafts } from "./drafts";
import { muted } from "./parts";
import { NO_RECORD_FILTERS, RECORD_PAGE, recordQuery, type RecordDraft } from "./rules";

/**
 * Records as rows (review M1): a count, cursor paging, the instance's
 * filters by account, time indexed, and a field's value, and a row per
 * record that opens it in a sheet. Newest indexed first unless turned round.
 * The paging and filters are kept while a record's sheet opens over them.
 */
export function recordsTab(panel: HTMLElement, root: HTMLElement, { api, basePath }: CoreInstance, drafts: LexiconDrafts, lexicon: () => LexiconDetail, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const view = drafts.records;
  const { nsid } = lexicon();
  const emptySlot = $<HTMLElement>("[data-slot=empty]");
  const listing = $<HTMLElement>("[data-slot=listing]");
  const count = $<HTMLElement>("[data-slot=count]");
  const order = $<HTMLButtonElement>("[data-action=order]");
  const toggle = $<HTMLButtonElement>("[data-action=filters]");
  const form = $<HTMLFormElement>("#record-filters");
  const problemLine = $<HTMLElement>("[data-slot=problem]");
  const clear = $<HTMLButtonElement>("[data-action=clear]");
  const apply = $<HTMLButtonElement>("[data-action=apply]");
  const unfiltered = $<HTMLElement>("[data-slot=unfiltered]");
  const list = $<HTMLElement>("[data-slot=list]");
  const pagerSlot = $<HTMLElement>("[data-slot=pager]");
  const icons = { up: root.querySelector<HTMLTemplateElement>("template[data-icon=sort-up]")!, down: root.querySelector<HTMLTemplateElement>("template[data-icon=sort-down]")! };
  let problem: string | null = null;
  let applying = false;
  let page: Resource<RecordPage>;
  let run: AbortController | undefined;
  signal.addEventListener("abort", () => run?.abort());

  const typeahead = actorTypeahead(
    form.querySelector<HTMLElement>("[data-typeahead]")!,
    {
      onInput: (account) => {
        view.draft = { ...view.draft, account };
        controls();
      },
    },
    signal,
  );
  const fields = [...form.querySelectorAll<HTMLInputElement>("input[data-draft]")];
  const fill = () => {
    typeahead.set(view.draft.account);
    for (const input of fields) input.value = view.draft[input.dataset.draft as keyof RecordDraft];
  };
  for (const input of fields) {
    input.addEventListener(
      "input",
      () => {
        view.draft = { ...view.draft, [input.dataset.draft!]: input.value };
        controls();
      },
      { signal },
    );
  }

  const load = () => {
    run?.abort();
    run = new AbortController();
    const filters = view.filters;
    const cursor = currentCursor(view.paging);
    page = resource(() => api.listRecords(nsid, { ...filters, cursor, limit: RECORD_PAGE }), draw, run.signal);
    draw();
  };
  const narrowed = () => filtersRecords({ ...view.filters, dir: undefined });

  const submit = async () => {
    problem = null;
    const next = recordQuery(view.draft, view.filters.dir);
    if (typeof next === "string") {
      problem = next;
      controls();
      return;
    }
    const account = view.draft.account.trim();
    if (account && !account.startsWith("did:")) {
      // A handle is resolved by the instance and checked both ways first.
      applying = true;
      controls();
      try {
        next.did = await confirmAccount(api, account);
      } catch (cause) {
        problem = cause instanceof Error ? cause.message : "That handle didn't resolve.";
        return;
      } finally {
        applying = false;
        controls();
      }
    }
    view.paging = firstPage();
    view.filters = next;
    load();
  };
  const clearAll = () => {
    view.draft = NO_RECORD_FILTERS;
    problem = null;
    view.paging = firstPage();
    view.filters = view.filters.dir ? { dir: view.filters.dir } : {};
    fill();
    load();
  };

  /** The order button, Filters, and the filter form. */
  function controls(): void {
    const asc = view.filters.dir === "asc";
    const words = asc ? "Oldest first; show newest first" : "Newest first; show oldest first";
    order.setAttribute("aria-label", words);
    order.dataset.tooltip = words;
    order.replaceChildren(cloneFrom(asc ? icons.up : icons.down));
    const active = [view.draft.account, view.draft.from, view.draft.to, view.draft.field].filter((v) => v.trim()).length;
    toggle.setAttribute("aria-expanded", String(view.panel));
    toggle.toggleAttribute("data-active", active > 0);
    toggle.querySelector(".hv-button-body > span:last-child")!.textContent = active > 0 ? `Filters (${active})` : "Filters";
    form.hidden = !view.panel;
    problemLine.textContent = problem ?? "";
    problemLine.hidden = !problem;
    clear.hidden = !(narrowed() || active > 0);
    apply.disabled = applying;
    apply.querySelector(".hv-button-body > span:last-child")!.textContent = applying ? "Checking…" : "Apply";
  }

  const row = (record: IndexedRecord) =>
    h(
      "li",
      null,
      h(
        "article",
        { class: "hv-row" },
        h(
          "div",
          { class: "hv-row-main" },
          h(
            "div",
            { class: "hv-row-head" },
            h("h3", { class: "hv-row-title" }, h("a", { class: "hv-row-link", href: `${basePath}${corePaths.record(nsid, record.did, record.rkey)}` }, record.rkey)),
            record.labels.length > 0 && h("span", { class: "hv-inline" }, record.labels.map((label) => badge(label, "warning"))),
          ),
          h(
            "dl",
            { class: "hv-facts hv-facts--two" },
            fact("at uri", record.uri, true),
            fact("owner", identity(api, record.handle, record.did)),
            fact("collection", record.collection),
            fact("created at", record.createdAt ? stacked(record.createdAt) : muted("not given")),
            fact("indexed at", record.indexedAt ? stacked(record.indexedAt) : muted("not recorded")),
            fact("cid", record.cid, true),
          ),
        ),
        h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→"),
      ),
    );

  function draw(): void {
    const loaded = page.get();
    const index = pageIndex(view.paging);
    const isNarrowed = narrowed();
    const total = lexicon().recordCount;
    // Decided from the first page, not the count, which may be missing.
    const empty = loaded.status === "ready" && loaded.data.records.length === 0 && !isNarrowed && index === 0;
    listing.hidden = empty;
    redraw(
      emptySlot,
      empty &&
        (lexicon().settings.indexed === false
          ? emptyState("No records yet", h("p", null, "Indexing is off. Turn it on in Settings to take records from the network."))
          : emptyState("No records yet")),
    );
    if (empty) return;
    const shown = loaded.status === "ready" ? loaded.data.records.length : 0;
    const said = view.filters.dir === "asc" ? "oldest indexed first" : "newest indexed first";
    count.textContent = isNarrowed
      ? loaded.status === "ready"
        ? `${formatCount(shown)} ${shown === 1 ? "match" : "matches"} on this page · ${said}`
        : "Filtering…"
      : total !== undefined
        ? `${formatCount(total)} ${total === 1 ? "record" : "records"} · ${said}`
        : said[0]!.toUpperCase() + said.slice(1);
    const ignored = loaded.status === "ready" && loaded.data.unfiltered;
    unfiltered.hidden = !ignored;
    unfiltered.textContent = ignored ? `This instance's HappyView release can't filter records yet, so these are only the matches among the ${RECORD_PAGE} records on this page.` : "";
    redraw(
      list,
      loaded.status === "loading"
        ? skeleton("Loading records…", 8)
        : loaded.status === "error"
          ? failed("records", loaded, page.reload)
          : shown === 0
            ? h(
                "div",
                { class: "hv-state hv-state--empty" },
                h("h2", { class: "hv-state-title" }, isNarrowed ? "No records match" : "No more records"),
                isNarrowed && h("div", { class: "hv-state-action" }, button({ onclick: clearAll }, "Clear filters")),
              )
            : h("ul", { class: "hv-rows", "aria-label": "Records" }, loaded.data.records.map(row)),
    );
    const cursor = loaded.status === "ready" ? loaded.data.cursor : undefined;
    redraw(
      pagerSlot,
      loaded.status === "ready" &&
        shown > 0 &&
        pager({
          label: "Record pages",
          index,
          pageSize: RECORD_PAGE,
          shown,
          total: isNarrowed ? undefined : total,
          hasNext: Boolean(cursor),
          status: isNarrowed ? `Page ${formatCount(index + 1)}` : undefined,
          onPrevious: () => {
            view.paging = previousPage(view.paging);
            load();
          },
          onNext: () => {
            if (!cursor) return;
            view.paging = nextPage(view.paging, cursor);
            load();
          },
        }),
    );
    controls();
  }

  order.addEventListener(
    "click",
    () => {
      view.paging = firstPage();
      view.filters = { ...view.filters, dir: view.filters.dir === "asc" ? undefined : "asc" };
      load();
    },
    { signal },
  );
  toggle.addEventListener(
    "click",
    () => {
      view.panel = !view.panel;
      controls();
    },
    { signal },
  );
  clear.addEventListener("click", clearAll, { signal });
  form.addEventListener(
    "submit",
    (event) => {
      event.preventDefault();
      void submit();
    },
    { signal },
  );
  fill();
  load();
}
