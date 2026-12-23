import type { Job, JobPage } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { button, fact, h, redraw, skeleton, type Child } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { failed, resource, type Resource } from "../../dom/resource";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { listing } from "../../ui/listing";
import { activeFilters, applyList, type FilterDef, type ListState } from "@happyview/design-system/behaviors";
import { jobSheet } from "./jobSheet";
import { duration, isBackfill, jobOutcome, progressLine } from "./jobFormat";
import { JOB_SORTS, jobFilters, STATUSES } from "./list";
import { backfillProgressView } from "./progress";
import { startDialog } from "./startDialog";

const PAGE_SIZE = 25;
const newest = (a: Job, b: Job) => b.createdAt.localeCompare(a.createdAt);
const muted = (text: string) => h("span", { class: "hv-muted" }, text);

/**
 * Background jobs, newest first (GET /admin/jobs), and one job in a sheet
 * over them at its own address. The instance searches, filters by status
 * and type, and orders by creation (happyview#613); the other sorts and the
 * date filters apply to the page shown.
 */
onInstance("[data-screen=jobs]", (root, instance, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const { api, basePath } = instance;
  const slot = $<HTMLElement>("[data-slot=list]");
  const search = $<HTMLInputElement>("[data-hv-search] input");
  const start = $<HTMLButtonElement>("[data-action=start]");
  let status: string | undefined;
  let typed = "";
  let paging: Paging = firstPage();
  let page: Resource<JobPage>;
  let types = "";

  let shownType: string | undefined;
  let shownDir: "asc" | undefined;

  const typeOf = (state: ListState) => state.filters.type?.choice;
  const dirOf = (state: ListState) => (state.sort === "created" && !state.descending ? ("asc" as const) : undefined);
  const controls = listing(
    root,
    "job",
    { sort: "created", descending: true, filters: {} },
    (next) => {
      if (typeOf(next) !== shownType || dirOf(next) !== shownDir) {
        paging = firstPage();
        load();
      } else draw();
    },
    signal,
  );

  const load = () => {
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
    const backfillRows = merged || others.status !== "ready" ? [] : others.data.filter((b) => !typed || [b.id, b.type, b.error ?? ""].some((v) => v.toLowerCase().includes(word)));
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
            h("ul", { class: "hv-rows", "aria-label": "Backfills" }, shownBackfills.map((job) => row(job, basePath))),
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
        h("ul", { class: "hv-rows", "aria-label": "Jobs" }, shown.map((job) => row(job, basePath))),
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
  }

  load();
  startDialog(root, instance, start, () => {
    page.reload();
    backfills.reload();
  }, signal);
  const route = resolveCoreRoute(relativePath(instance));
  if (route.screen === "job") jobSheet(root, instance, route.id, signal);
});

/** A job in the list: its type, id and status, any progress, and when it ran. */
function row(job: Job, basePath: string): HTMLLIElement {
  const progress = progressLine(job.progress);
  const ran = duration(job);
  const outcome = jobOutcome(job);
  const failedHere = job.status === "failed" || outcome.label === "failed";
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
            h("a", { class: "hv-row-link", href: `${basePath}${corePaths.job(job.id)}` }, job.type),
            h("span", { class: "hv-row-kicker hv-mono" }, job.id),
          ),
          badge(outcome.label, outcome.tone),
        ),
        isBackfill(job) && backfillProgressView(job),
        h(
          "dl",
          { class: "hv-facts" },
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
