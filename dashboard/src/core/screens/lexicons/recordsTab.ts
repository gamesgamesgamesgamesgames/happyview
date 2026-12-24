import { openDialog } from "@happyview/design-system/behaviors";
import { confirmAccount } from "../../data/actors";
import { filtersRecords, type IndexedRecord, type LexiconDetail, type RecordDeletion, type RecordPage } from "../../data/types";
import { cloneFrom, stacked } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { identity } from "../../dom/controls";
import { button, emptyState, fact, h, redraw, skeleton } from "../../dom/h";
import { host } from "../../dom/host";
import { actionMenu, type ActionEntry } from "../../dom/menu";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage } from "../../dom/pager";
import { failed, resource, type Resource } from "../../dom/resource";
import { formatCount } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { viewing } from "../../shell/viewer";
import { toast } from "../../ui/toasts";
import { actorTypeahead } from "../../ui/typeahead";
import type { LexiconDrafts } from "./drafts";
import { muted, recordLabels } from "./parts";
import { NO_RECORD_FILTERS, RECORD_PAGE, recordQuery, type RecordDraft } from "./rules";

/**
 * Records as rows (review M1): a count, cursor paging, the instance's
 * filters by account, time indexed, and a field's value, and a row per
 * record that opens it in a sheet. Newest indexed first unless turned round.
 * The paging and filters are kept while a record's sheet opens over them.
 * Records on a page can be selected and deleted, and the whole collection
 * checked against its PDSes or deleted, each as a job.
 */
export function recordsTab(panel: HTMLElement, root: HTMLElement, instance: CoreInstance, drafts: LexiconDrafts, lexicon: () => LexiconDetail, signal: AbortSignal): void {
  const { api, basePath } = instance;
  const viewer = viewing(instance);
  const $ = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const dialog = (id: string) => root.querySelector<HTMLDialogElement>(`#${id}`)!;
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
  const selectionSlot = $<HTMLElement>("[data-slot=selection]");
  const collectionSlot = $<HTMLElement>("[data-slot=collection]");
  const deleteSelected = dialog("records-delete-selected");
  const deleteAll = dialog("records-delete-all");
  const check = dialog("records-check");
  let selected = new Set<string>();
  let deletion: RecordDeletion | undefined;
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
    selected = new Set();
    const filters = view.filters;
    const cursor = currentCursor(view.paging);
    page = resource(() => api.listRecords(nsid, { ...filters, cursor, limit: RECORD_PAGE }), draw, run.signal);
    draw();
  };
  const narrowed = () => filtersRecords({ ...view.filters, dir: undefined });

  let submitted = 0;
  const submit = async () => {
    const mine = ++submitted;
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
      let did: string;
      try {
        did = await confirmAccount(api, account);
      } catch (cause) {
        if (mine === submitted && !signal.aborted) problem = cause instanceof Error ? cause.message : "That handle didn't resolve.";
        return;
      } finally {
        if (mine === submitted && !signal.aborted) {
          applying = false;
          controls();
        }
      }
      if (mine !== submitted || signal.aborted) return;
      next.did = did;
    }
    view.paging = firstPage();
    view.filters = next;
    load();
  };
  const clearAll = () => {
    submitted += 1;
    applying = false;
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

  const pick = viewer.holds("records:delete");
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
            h(
              "h3",
              { class: "hv-row-title" },
              pick &&
                h(
                  "label",
                  { class: "hv-check hv-layered" },
                  h("input", {
                    type: "checkbox",
                    "aria-label": `Select record ${record.rkey}`,
                    "data-keep": `record-select-${record.uri}`,
                    checked: selected.has(record.uri),
                    onchange: (event: Event) => {
                      if ((event.currentTarget as HTMLInputElement).checked) selected.add(record.uri);
                      else selected.delete(record.uri);
                      drawSelection();
                    },
                  }),
                ),
              h("a", { class: "hv-row-link", href: `${basePath}${corePaths.record(nsid, record.did, record.rkey)}` }, record.rkey),
            ),
            record.labels.length > 0 && recordLabels(record),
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

  const pageRecords = () => {
    const loaded = page.get();
    return loaded.status === "ready" ? loaded.data.records : [];
  };

  function drawSelection(): void {
    const records = pageRecords();
    if (!pick || records.length === 0) return redraw(selectionSlot, null);
    const picked = records.filter((r) => selected.has(r.uri));
    const all = h("input", {
      type: "checkbox",
      "data-keep": "record-select-all",
      checked: picked.length === records.length,
      onchange: (event: Event) => {
        selected = (event.currentTarget as HTMLInputElement).checked ? new Set(records.map((r) => r.uri)) : new Set();
        draw();
      },
    });
    all.indeterminate = picked.length > 0 && picked.length < records.length;
    redraw(selectionSlot, [
      h("label", { class: "hv-check" }, all, picked.length > 0 ? `${formatCount(picked.length)} selected` : "Select all on this page"),
      picked.length > 0 &&
        button(
          { size: "sm", variant: "danger", "data-keep": "record-delete-selected", onclick: (event) => openSelectedDelete(event.currentTarget as HTMLElement) },
          `Delete ${formatCount(picked.length)}`,
        ),
    ]);
  }

  const openSelectedDelete = (opener: HTMLElement) => {
    const count = pageRecords().filter((r) => selected.has(r.uri)).length;
    deleteSelected.querySelector(".hv-dialog-title")!.textContent = `Delete ${formatCount(count)} ${count === 1 ? "record" : "records"} from the index?`;
    openDialog(deleteSelected, opener);
  };
  confirming(
    deleteSelected,
    async () => {
      const uris = pageRecords()
        .filter((r) => selected.has(r.uri))
        .map((r) => r.uri);
      const results = await Promise.allSettled(uris.map((uri) => api.deleteRecord(uri)));
      const failures = results.filter((r) => r.status === "rejected").length;
      const done = uris.length - failures;
      if (done === 0) throw results.find((r): r is PromiseRejectedResult => r.status === "rejected")?.reason;
      if (failures === 0) toast(`Deleted ${formatCount(done)} ${done === 1 ? "record" : "records"}.`);
      else toast(`Deleted ${formatCount(done)} of ${formatCount(uris.length)} records. ${formatCount(failures)} couldn't be deleted.`, "error");
      drafts.reload();
      load();
    },
    {},
    signal,
  );

  /** Check against PDSes and Delete every record, for whoever may. */
  function drawCollection(): void {
    const items: ActionEntry[] = [];
    if (viewer.holds("records:read")) items.push({ label: "Check against PDSes", onSelect: () => openCheck() });
    if (viewer.holds("records:delete-collection") && viewer.holds("records:delete")) {
      items.push({ label: "Delete every record", tone: "danger", onSelect: () => void openDeleteAll() });
    }
    const into = collectionSlot.querySelector<HTMLElement>("[data-hv-menu]") ?? undefined;
    collectionSlot.hidden = items.length === 0;
    const menu = actionMenu({ id: "records-collection", label: "Collection", items, appearance: "button", into });
    if (!menu.isConnected) collectionSlot.replaceChildren(menu);
  }

  const reportOnly = check.querySelector<HTMLInputElement>("[data-slot=report-only]")!;
  const checkLabel = () => {
    const confirm = check.querySelector("[data-confirm] .hv-button-body > span:last-child")!;
    confirm.textContent = reportOnly.checked ? "Check" : "Check and delete";
    check.querySelector("[data-confirm]")!.classList.toggle("hv-button--danger", !reportOnly.checked);
    check.querySelector("[data-confirm]")!.classList.toggle("hv-button--primary", reportOnly.checked);
  };
  const openCheck = () => {
    check.querySelector("[data-slot=name]")!.textContent = nsid;
    reportOnly.checked = true;
    reportOnly.disabled = !viewer.holds("records:delete");
    checkLabel();
    openDialog(check, collectionSlot.querySelector<HTMLElement>("button"));
  };
  check.setAttribute("aria-describedby", "records-check-effect");
  reportOnly.addEventListener("change", checkLabel, { signal });
  confirming(
    check,
    async () => {
      const { jobId } = await api.reconcileCollection(nsid, { apply: !reportOnly.checked });
      host().navigate(`${basePath}${corePaths.job(jobId)}`);
    },
    {},
    signal,
  );

  const nameInput = deleteAll.querySelector<HTMLInputElement>("#records-delete-all-name")!;
  const drawDeleteAll = (vacuum: boolean) => {
    const known = deletion;
    const refused = known !== undefined && !known.deletable;
    deleteAll.querySelector(".hv-dialog-title")!.textContent = `Delete every record in ${nsid}?`;
    deleteAll.querySelector("[data-slot=effect]")!.textContent = refused
      ? (known.reason ?? "This instance can't delete this collection's records.")
      : `${known?.count != null ? `${formatCount(known.count)} ${known.count === 1 ? "record" : "records"}` : "Every record"} indexed here will be deleted by a job. The lexicon stays, and so do the records in their owners' repos, so a backfill indexes them again.`;
    deleteAll.querySelector<HTMLElement>("[data-slot=confirm-field]")!.hidden = refused;
    deleteAll.querySelector("[data-slot=name]")!.textContent = nsid;
    nameInput.placeholder = nsid;
    deleteAll.querySelector<HTMLElement>("[data-slot=vacuum]")!.hidden = refused || !vacuum;
    const link = deleteAll.querySelector<HTMLAnchorElement>("[data-slot=database]")!;
    link.href = `${basePath}${corePaths.observability("database")}`;
    link.hidden = !viewer.holds("settings:manage");
  };
  const openDeleteAll = async () => {
    deletion = undefined;
    const [counted, status] = await Promise.all([api.recordDeletion(nsid).catch(() => undefined), api.getDatabaseStatus().catch(() => undefined)]);
    deletion = counted;
    drawDeleteAll(status?.backend === "sqlite" && status.vacuum !== null && !status.vacuum.completedAt);
    openDialog(deleteAll, collectionSlot.querySelector<HTMLElement>("button"));
  };
  deleteAll.setAttribute("aria-describedby", "records-delete-all-effect");
  confirming(
    deleteAll,
    async () => {
      const { jobId } = await api.deleteCollectionRecords(nsid);
      host().navigate(`${basePath}${corePaths.job(jobId)}`);
    },
    { ready: () => deletion?.deletable !== false && nameInput.value.trim() === nsid, enter: true },
    signal,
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
    drawSelection();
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
  drawCollection();
  load();
}
