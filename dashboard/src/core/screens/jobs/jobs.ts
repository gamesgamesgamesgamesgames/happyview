import type { Job, JobPage } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { button, fact, h, redraw, skeleton, type Child } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { failed, resource, type Resource } from "../../dom/resource";
import { corePaths, resolveCoreRoute } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { listMemory } from "../../shell/listMemory";
import { viewing } from "../../shell/viewer";
import { listing } from "../../ui/listing";
import { memberNames } from "../../ui/memberName";
import { tabNav } from "../../ui/tabNav";
import { toast } from "../../ui/toasts";
import { activeFilters, applyList, openDialog, type FilterDef, type ListState } from "@happyview/design-system/behaviors";
import { accountsOf } from "./backfillRules";
import { jobSheet } from "./jobSheet";
import { duration, isBackfill, jobOutcome, progressLine } from "./jobFormat";
import { JOB_SORTS, jobFilters, STATUSES } from "./list";
import { backfillProgressView } from "./progress";
import { schedulesPanel } from "./schedules";
import { startDialog } from "./startDialog";

const PAGE_SIZE = 25;
/** How often the list is read again while any job in it moves. */
const POLL_MS = 5000;
const MOVING = ["pending", "running", "pausing", "cancelling"];
/** The search param that opens Start backfill on a collection, as a hint after adding a record script links to. */
const COLLECTION_PARAM = "collection";
const newest = (a: Job, b: Job) => b.createdAt.localeCompare(a.createdAt);
const muted = (text: string) => h("span", { class: "hv-muted" }, text);

/** Jobs and their schedules, as tabs; a job or a schedule opens in a sheet over its tab at its own address. */
onInstance("[data-screen=jobs]", (root, instance, signal) => {
  const route = resolveCoreRoute(relativePath(instance));
  const tab = route.screen === "schedules" || route.screen === "schedule" ? "schedules" : "jobs";
  tabNav(root.querySelector("[data-tabs]")!, instance.basePath, tab === "jobs" ? corePaths.jobs() : corePaths.schedules());
  for (const panel of root.querySelectorAll<HTMLElement>("[data-panel]")) panel.hidden = panel.dataset.panel !== tab;
  const panel = root.querySelector<HTMLElement>(`[data-panel=${tab}]`)!;
  if (tab === "schedules") return schedulesPanel(panel, root, instance, route.screen === "schedule" ? route.id : null, signal);
  jobsPanel(panel, root, instance, route.screen !== "job", signal);
  if (route.screen === "job") jobSheet(root, instance, route.id, signal);
});

/**
 * Background jobs, newest first (GET /admin/jobs). The instance searches,
 * filters by status and type, and orders by creation (happyview#613); the
 * other sorts and the date filters apply to the page shown. Read again
 * while any job shown moves.
 */
function jobsPanel(root: HTMLElement, screen: HTMLElement, instance: CoreInstance, atList: boolean, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const { api, basePath } = instance;
  const name = memberNames(api, signal);
  const slot = $<HTMLElement>("[data-slot=list]");
  const search = $<HTMLInputElement>("[data-hv-search] input");
  const start = $<HTMLButtonElement>("[data-action=start]");
  const clearAll = $<HTMLButtonElement>("[data-action=clear-all]");
  const memory = listMemory(
    "[data-screen=jobs]",
    `jobs ${basePath}`,
    (): { status?: string; typed: string; paging: Paging; list: ListState } => ({ typed: "", paging: firstPage(), list: { sort: "created", descending: true, filters: {} } }),
    { atList, signal },
  );
  const kept = memory.state;
  let { status, typed, paging } = kept;
  search.value = typed;
  let page: Resource<JobPage>;
  let types = "";

  let shownType: string | undefined;
  let shownDir: "asc" | undefined;

  const typeOf = (state: ListState) => state.filters.type?.choice;
  const dirOf = (state: ListState) => (state.sort === "created" && !state.descending ? ("asc" as const) : undefined);
  const controls = listing(
    root,
    "job",
    kept.list,
    (next) => {
      if (typeOf(next) !== shownType || dirOf(next) !== shownDir) {
        paging = firstPage();
        load();
      } else {
        kept.list = next;
        draw();
      }
    },
    signal,
  );

  const load = () => {
    Object.assign(kept, { status, typed, paging, list: controls.get() });
    const cursor = currentCursor(paging);
    const state = controls.get();
    shownType = typeOf(state);
    shownDir = dirOf(state);
    const query = { status, cursor, limit: PAGE_SIZE, type: shownType, q: typed || undefined, dir: shownDir, includeBackfills: true };
    page = resource(() => api.listJobs(query), draw, signal);
    draw();
  };
  // An instance before #613 keeps backfills apart, all in one list: their own section, so they don't break the jobs' pages.
  const backfills = resource(() => api.listBackfills(), draw, signal);

  const statusMenu = () =>
    choiceMenu({
      id: "job-status",
      fill: false,
      value: status ?? "",
      label: status ? `Status: ${status}` : "Status: any",
      options: [{ value: "", label: "Any status" }, ...STATUSES.map((s) => ({ value: s, label: s }))],
      onSelect: (value) => {
        status = value || undefined;
        $(`#job-status > button .hv-button-body > span`).textContent = status ? `Status: ${status}` : "Status: any";
        paging = firstPage();
        load();
      },
    });
  redraw($("[data-slot=status]"), statusMenu());

  let timer: ReturnType<typeof setTimeout> | undefined;
  search.addEventListener(
    "input",
    () => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        typed = search.value.trim();
        paging = firstPage();
        load();
      }, 300);
    },
    { signal },
  );
  signal.addEventListener("abort", () => clearTimeout(timer));

  /** The type filter offers what either list holds, and the one chosen. */
  const offerTypes = (filters: FilterDef<Job>[]) => {
    const options = (filters[0] as Extract<FilterDef<Job>, { kind: "choice" }>).options;
    const key = options.map((o) => o.value).join("\n");
    if (key === types) return;
    types = key;
    const old = $<HTMLElement>("#job-filters-type");
    const menu = choiceMenu({ id: "job-filters-type", labelledby: "job-filters-type-label", value: "", options: [{ value: "", label: "Any" }, ...options], onSelect: () => {} });
    menu.dataset.filter = "type";
    old.replaceWith(menu);
    controls.set(controls.get());
  };

  const showAll = () => {
    status = undefined;
    redraw($("[data-slot=status]"), statusMenu());
    search.value = "";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    clearTimeout(timer);
    typed = "";
    controls.set({ ...controls.get(), filters: {} });
    paging = firstPage();
    load();
  };

  function draw(): void {
    const state = page.get();
    const list = controls.get();
    start.hidden = state.status === "error";
    const merged = state.status === "ready" && state.data.backfillsMerged === true;
    const loaded = state.status === "ready" ? state.data.jobs : [];
    const others = backfills.get();
    const word = typed.toLowerCase();
    const backfillRows = merged || others.status !== "ready" ? [] : others.data.filter((b) => !typed || [b.id, b.type, b.error ?? "", b.backfill?.collection ?? ""].some((v) => v.toLowerCase().includes(word)));
    const type = typeOf(list);
    const filters = jobFilters([...loaded, ...backfillRows], type);
    offerTypes(filters);
    const shown = applyList(loaded, list, JOB_SORTS, filters, newest);
    const shownBackfills = applyList(
      backfillRows.filter((b) => !status || b.status === status),
      list,
      JOB_SORTS,
      filters,
      newest,
    );
    const first = pageIndex(paging) === 0;
    const within =
      state.status === "ready" &&
      (activeFilters({ ...list, filters: { ...list.filters, type: {} } }) > 0 || list.sort !== "created") &&
      (state.data.cursor || !first) &&
      h("p", { class: "hv-sub" }, `Sorted and filtered within this page of ${state.data.jobs.length} jobs.`);
    const others$ =
      !merged && others.status === "error"
        ? h(
            "p",
            { class: "hv-sub", role: "status" },
            `Backfills couldn't load: ${others.message} `,
            button({ variant: "ghost", size: "sm", onclick: backfills.reload }, "Try again"),
          )
        : shownBackfills.length > 0 &&
          first &&
          h(
            "section",
            { class: "hv-section", "aria-labelledby": "backfills-heading" },
            h("h2", { id: "backfills-heading", class: "hv-section-title" }, "backfills"),
            h("ul", { class: "hv-rows", "aria-label": "Backfills" }, shownBackfills.map(row)),
          );
    let main: Child;
    if (state.status === "loading") main = skeleton("Loading jobs…");
    else if (state.status === "error") main = failed("jobs", state, page.reload);
    else if (state.data.jobs.length === 0 && shownBackfills.length > 0 && first) main = null;
    else if (state.data.jobs.length === 0) {
      const narrowed = Boolean(status || type || typed);
      main = h(
        "div",
        { class: "hv-state hv-state--empty" },
        h("h2", { class: "hv-state-title" }, narrowed ? "No jobs match" : "No jobs yet"),
        narrowed && h("div", { class: "hv-state-action" }, button({ onclick: showAll }, "Show all jobs")),
      );
    } else {
      const { cursor } = state.data;
      main = [
        ...(merged ? [] : [h("h2", { class: "hv-section-title" }, "jobs")]),
        h("ul", { class: "hv-rows", "aria-label": "Jobs" }, shown.map(row)),
        pager({
            label: "Job pages",
            index: pageIndex(paging),
            pageSize: PAGE_SIZE,
            shown: state.data.jobs.length,
            hasNext: Boolean(cursor),
            onPrevious: () => {
              paging = previousPage(paging);
              load();
            },
            onNext: () => {
              if (!cursor) return;
              paging = nextPage(paging, cursor);
              load();
            },
          }),
      ];
    }
    redraw(slot, [within, others$, main]);
    if (state.status !== "loading") memory.drawn();
    clearAll.hidden = start.hidden;
    root.dispatchEvent(new Event("hv-jobs-drawn"));
  }

  let poll: ReturnType<typeof setInterval> | undefined;
  const moving = () => {
    const shown = page.get();
    const others = backfills.get();
    return [...(shown.status === "ready" ? shown.data.jobs : []), ...(others.status === "ready" ? others.data : [])].some((j) => MOVING.includes(j.status));
  };
  const watch = () => {
    const keep = moving() && document.visibilityState !== "hidden";
    if (keep && poll === undefined) {
      poll = setInterval(() => {
        page.reload();
        backfills.reload();
      }, POLL_MS);
    } else if (!keep && poll !== undefined) {
      clearInterval(poll);
      poll = undefined;
    }
  };
  document.addEventListener("visibilitychange", watch, { signal });
  signal.addEventListener("abort", () => clearInterval(poll));
  root.addEventListener("hv-jobs-drawn", watch, { signal });

  load();
  const starting = startDialog(screen, instance, start, () => {
    page.reload();
    backfills.reload();
  }, signal);
  const linked = new URLSearchParams(location.search).get(COLLECTION_PARAM);
  if (linked) {
    const url = new URL(location.href);
    url.searchParams.delete(COLLECTION_PARAM);
    history.replaceState(history.state, "", url);
    if (viewing(instance).holds("backfill:create")) starting.open(linked);
  }

  const clearing = screen.querySelector<HTMLDialogElement>("#job-clear-all")!;
  clearAll.addEventListener("click", () => openDialog(clearing, clearAll), { signal });
  confirming(
    clearing,
    async () => {
      await api.clearAllBackfillDetails();
      toast("Cleared every finished backfill's details.");
    },
    {},
    signal,
  );

  /** A job in the list: its type, id and status, any progress, and when it ran. */
  function row(job: Job): HTMLLIElement {
    return jobRow(job, basePath, name);
  }
}

/** A job in the list: its type, id and status, any progress, and when it ran; a backfill's collection and accounts. */
function jobRow(job: Job, basePath: string, name: (did: string) => HTMLElement): HTMLLIElement {
  const progress = progressLine(job.progress);
  const ran = duration(job);
  const outcome = jobOutcome(job);
  const failedHere = job.status === "failed" || outcome.label === "failed";
  const b = job.backfill;
  const accounts = b && accountsOf(b);
  return h(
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
            h("a", { class: "hv-row-link", href: `${basePath}${corePaths.job(job.id)}`, "data-keep": `job-${job.id}` }, job.type),
            h("span", { class: "hv-row-kicker hv-mono" }, job.id),
          ),
          badge(outcome.label, outcome.tone),
        ),
        isBackfill(job) && backfillProgressView(job),
        h(
          "dl",
          { class: "hv-facts" },
          b && fact("collection", b.collection ? h("span", { class: "hv-mono hv-break" }, b.collection) : muted("every collection")),
          b && fact("accounts", typeof accounts === "string" ? accounts : name(accounts!.did)),
          !b && job.createdBy && fact("created by", job.createdBy.startsWith("did:") ? name(job.createdBy) : job.createdBy),
          fact("created at", stacked(job.createdAt)),
          // A completed job with an error failed; one left to the store needed nothing here.
          fact(
            failedHere ? "error" : "progress",
            failedHere ? h("span", null, job.error ?? "failed") : outcome.handedOff ? muted("none needed here") : (progress ?? muted("none reported")),
          ),
          fact(job.completedAt ? "ran for" : "running for", [ran ?? muted("not started"), job.attempt > 1 && h("span", { class: "hv-sub" }, `attempt ${job.attempt}`)]),
        ),
      ),
      h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→"),
    ),
  );
}
