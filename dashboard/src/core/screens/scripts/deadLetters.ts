import { openDialog } from "@happyview/design-system/behaviors";
import type { DeadLetter, DeadLetterPage } from "../../data/types";
import { badge, cloneFrom, stacked } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { button, emptyState, fact, h, loading, redraw, skeleton } from "../../dom/h";
import { actionMenu } from "../../dom/menu";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { pending, resource, type Resource } from "../../dom/resource";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { focusToolbar } from "../toolbar";

const DEAD_PAGE = 25;

/**
 * Events a script failed on every retry (GET /admin/dead-letters), newest
 * first, unresolved by default. Retry runs the event through its script
 * again; dismiss marks it resolved without running it.
 */
export function deadLettersPanel(panel: HTMLElement, root: HTMLElement, { api, basePath }: CoreInstance, signal: AbortSignal): void {
  const within = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const filterSlot = within<HTMLElement>("[data-slot=filter]");
  const failureLine = within<HTMLElement>("[data-slot=failure]");
  const slot = within<HTMLElement>("[data-slot=list]");
  const pagerSlot = within<HTMLElement>("[data-slot=pager]");
  const dismissing = root.querySelector<HTMLDialogElement>("#script-dead-dismiss")!;
  const icon = (name: string) => cloneFrom(root.querySelector<HTMLTemplateElement>(`template[data-icon=${name}]`)!);
  let resolved = false;
  let paging: Paging = firstPage();
  let busy: string | null = null;
  let dismissId: string | null = null;
  let page: Resource<DeadLetterPage>;
  let run: AbortController | null = null;
  const filterMenu = h("div");
  filterSlot.append(filterMenu);

  const load = () => {
    run?.abort();
    const mine = (run = new AbortController());
    signal.addEventListener("abort", () => mine.abort(), { signal: mine.signal });
    const cursor = currentCursor(paging);
    page = resource(() => api.listDeadLetters({ resolved, cursor, limit: DEAD_PAGE }), draw, mine.signal);
    draw();
  };
  const show = (next: { resolved?: boolean; paging: Paging }) => {
    resolved = next.resolved ?? resolved;
    paging = next.paging;
    load();
  };

  const retry = async (letter: DeadLetter, press: HTMLButtonElement) => {
    busy = letter.id;
    loading(press, true);
    failureLine.hidden = true;
    try {
      await api.retryDeadLetter(letter.id);
      page.reload();
    } catch (cause) {
      failureLine.textContent = cause instanceof Error ? cause.message : "The retry didn't start. Try again.";
      failureLine.hidden = false;
    } finally {
      busy = null;
      if (press.isConnected) loading(press, false);
    }
  };

  confirming(
    dismissing,
    async () => {
      if (!dismissId) return;
      await api.dismissDeadLetter(dismissId);
      page.reload();
    },
    { after: focusToolbar },
    signal,
  );

  const card = (letter: DeadLetter) => {
    const what = letter.uri ?? letter.lexicon;
    const dismiss = button(
      {
        variant: "ghost",
        "aria-label": `Dismiss the failure on ${what}`,
        "data-keep": `dead-dismiss-${letter.id}`,
        "data-needs": "dead-letters:manage",
        onclick: (event) => {
          dismissId = letter.id;
          openDialog(dismissing, event.currentTarget as HTMLElement);
        },
      },
      "Dismiss",
    );
    dismiss.querySelector(".hv-button-body")!.prepend(icon("close"));
    const again = button(
      { "aria-label": `Retry the failure on ${what}`, "data-keep": `dead-retry-${letter.id}`, "data-needs": "dead-letters:manage", onclick: () => void retry(letter, again) },
      "Retry",
    );
    if (busy === letter.id) loading(again, true);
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
              "h2",
              { class: "hv-row-title" },
              h("a", { class: "hv-layered", href: `${basePath}${corePaths.lexicon(letter.lexicon, "scripts")}` }, letter.lexicon),
              h("span", { class: "hv-row-kicker" }, letter.action),
            ),
            letter.resolvedAt && badge("resolved", "success"),
          ),
          h(
            "dl",
            { class: "hv-facts" },
            fact("error", h("span", null, letter.error), true),
            fact("record", letter.uri ?? h("span", { class: "hv-muted" }, "none")),
            fact("failed at", stacked(letter.createdAt)),
            fact("attempts", String(letter.attempts)),
          ),
          !letter.resolvedAt && h("div", { class: "hv-row-foot hv-layered" }, dismiss, again),
        ),
      ),
    );
  };

  function draw(): void {
    actionMenu({
      id: "dead-letter-filter",
      label: resolved ? "Showing resolved" : "Showing unresolved",
      icon: icon("filter"),
      appearance: "icon",
      into: filterMenu,
      items: [
        { label: "Unresolved", checked: !resolved, onSelect: () => show({ resolved: false, paging: firstPage() }) },
        { label: "Resolved", checked: resolved, onSelect: () => show({ resolved: true, paging: firstPage() }) },
      ],
    });
    const loaded = page.get();
    redraw(
      slot,
      loaded.status === "loading"
        ? skeleton("Loading dead letters…")
        : (pending(loaded, "dead letters", page.reload) ??
            (loaded.status === "ready" && loaded.data.deadLetters.length === 0
              ? emptyState(resolved ? "Nothing resolved yet" : "No dead letters")
              : loaded.status === "ready" && h("ul", { class: "hv-rows", "aria-label": "Dead letters" }, loaded.data.deadLetters.map(card)))),
    );
    const data = loaded.status === "ready" ? loaded.data : null;
    redraw(
      pagerSlot,
      data &&
        data.deadLetters.length > 0 &&
        pager({
          label: "Dead letter pages",
          index: pageIndex(paging),
          pageSize: DEAD_PAGE,
          shown: data.deadLetters.length,
          hasNext: Boolean(data.cursor),
          onPrevious: () => show({ paging: previousPage(paging) }),
          onNext: () => data.cursor && show({ paging: nextPage(paging, data.cursor) }),
        }),
    );
  }

  load();
}
