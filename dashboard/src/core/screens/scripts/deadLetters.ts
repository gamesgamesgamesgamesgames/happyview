import { openDialog } from "@happyview/design-system/behaviors";
import { AdminApiError } from "../../data/api";
import type { DeadLetter, DeadLetterDetail, DeadLetterPage, DeadLetterStatus, DeadLetterTarget } from "../../data/types";
import { badge, cloneFrom, stacked } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { button, emptyState, fact, h, loading, redraw, skeleton, type Child } from "../../dom/h";
import { host } from "../../dom/host";
import { actionMenu, choiceMenu } from "../../dom/menu";
import { headerPart } from "../../dom/pageHeader";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { pending, resource, staleNotice, viewState, type Resource } from "../../dom/resource";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { listMemory } from "../../shell/listMemory";
import { memberNames } from "../../ui/memberName";
import { toast } from "../../ui/toasts";
import { focusToolbar } from "../toolbar";
import {
  bulkMessage,
  canReindex,
  canRetry,
  DEAD_LETTERS_CHANGED,
  eligible,
  failedScript,
  letterKind,
  letterTitle,
  recordOf,
  type DeadLetterAction,
} from "./deadLetterRules";
import { eventLabel } from "./rules";

const DEAD_PAGE = 25;
const STATUS_LABELS: Record<DeadLetterStatus, string> = { unresolved: "Showing unresolved", resolved: "Showing resolved", all: "Showing all" };
const DONE: Record<Exclude<DeadLetterAction, "dismiss">, string> = { retry: "Retried.", reindex: "Re-indexed." };
const muted = (text: string) => h("span", { class: "hv-muted" }, text);

/** Why a retry or re-index didn't take. A retry that ran and failed again has its new error saved. */
function failure(action: DeadLetterAction, cause: unknown): string {
  if (cause instanceof AdminApiError && cause.kind === "server" && action === "retry") return "It failed again. Its error is the new one.";
  const reason = cause instanceof Error ? cause.message : "Try again.";
  return action === "reindex" ? `Couldn't re-index it: ${reason}` : `Couldn't ${action} it: ${reason}`;
}

/**
 * Events a script failed on every retry (GET /admin/dead-letters), newest
 * first, unresolved by default, in one collection or all. Each can be
 * retried, re-indexed from its data server when it's a record's, or
 * dismissed, one at a time, those selected on the page, or every unresolved
 * one. One opens in a sheet at its own address, with its record.
 */
export function deadLettersPanel(panel: HTMLElement, root: HTMLElement, instance: CoreInstance, open: string | null, signal: AbortSignal): void {
  const { api, basePath } = instance;
  const within = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const selectionSlot = within<HTMLElement>("[data-slot=selection]");
  const collectionSlot = within<HTMLElement>("[data-slot=collection]");
  const allSlot = within<HTMLElement>("[data-slot=all]");
  const slot = within<HTMLElement>("[data-slot=list]");
  const pagerSlot = within<HTMLElement>("[data-slot=pager]");
  const dismissing = root.querySelector<HTMLDialogElement>("#script-dead-dismiss")!;
  const everything = root.querySelector<HTMLDialogElement>("#script-dead-all")!;
  const sheet = root.querySelector<HTMLDialogElement>("#script-dead-sheet")!;
  const icon = (name: string) => cloneFrom(root.querySelector<HTMLTemplateElement>(`template[data-icon=${name}]`)!);
  const name = memberNames(api, signal);
  const memory = listMemory(
    "[data-screen=scripts]",
    `dead-letters ${basePath}`,
    (): { status: DeadLetterStatus; collection: string; paging: Paging } => ({ status: "unresolved", collection: "", paging: firstPage() }),
    { atList: open === null, signal },
  );
  let { status, collection, paging } = memory.state;
  let selected = new Set<string>();
  let busy: { id: string; action: DeadLetterAction } | null = null;
  let bulkBusy: DeadLetterAction | null = null;
  let dismissTarget: DeadLetterTarget = { ids: [] };
  let allAction: DeadLetterAction = "retry";
  let records: string[] = [];
  let page: Resource<DeadLetterPage>;
  let run: AbortController | null = null;
  const filterMenu = h("div");
  within("[data-slot=filter]").append(filterMenu);
  const allMenu = h("div");
  allSlot.append(allMenu);

  api.listLexicons().then(
    (list) => {
      if (signal.aborted) return;
      records = list.filter((l) => l.type === "record").map((l) => l.nsid);
      draw();
    },
    () => undefined,
  );

  const changed = () => {
    page.reload();
    document.dispatchEvent(new CustomEvent(DEAD_LETTERS_CHANGED));
  };

  const load = () => {
    run?.abort();
    const mine = (run = new AbortController());
    signal.addEventListener("abort", () => mine.abort(), { signal: mine.signal });
    const cursor = currentCursor(paging);
    selected = new Set();
    page = resource(() => api.listDeadLetters({ status, collection: collection || undefined, cursor, limit: DEAD_PAGE }), draw, mine.signal);
    draw();
  };
  const show = (next: { status?: DeadLetterStatus; collection?: string; paging: Paging }) => {
    status = next.status ?? status;
    collection = next.collection ?? collection;
    paging = next.paging;
    Object.assign(memory.state, { status, collection, paging });
    load();
  };

  const act = async (letter: DeadLetter, action: Exclude<DeadLetterAction, "dismiss">) => {
    if (busy) return;
    busy = { id: letter.id, action };
    draw();
    try {
      await (action === "retry" ? api.retryDeadLetter(letter.id) : api.reindexDeadLetter(letter.id));
      toast(DONE[action]);
    } catch (cause) {
      toast(failure(action, cause), "error");
    } finally {
      busy = null;
      changed();
    }
  };

  const shown = () => {
    const loaded = page.get();
    return loaded.status === "ready" ? loaded.data.deadLetters : [];
  };

  const runSelected = async (action: Exclude<DeadLetterAction, "dismiss">) => {
    const ids = eligible(
      shown().filter((l) => selected.has(l.id)),
      action,
    );
    if (bulkBusy || ids.length === 0) return;
    bulkBusy = action;
    draw();
    try {
      const said = bulkMessage(action, await api.bulkDeadLetters(action, { ids }));
      toast(said.text, said.failed ? "error" : undefined);
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : "That didn't work. Try again.", "error");
    } finally {
      bulkBusy = null;
      changed();
    }
  };

  const askDismiss = (target: DeadLetterTarget, opener: HTMLElement) => {
    dismissTarget = target;
    const many = "ids" in target && target.ids.length > 1;
    dismissing.querySelector(".hv-dialog-title")!.textContent = many ? `Dismiss ${target.ids.length} failures?` : "Dismiss this failure?";
    dismissing.querySelector("[data-slot=body]")!.textContent = many ? "Their events won't be run again." : "Its event won't be run again.";
    openDialog(dismissing, opener);
  };

  const askAll = (action: DeadLetterAction, opener: HTMLElement) => {
    allAction = action;
    const scope = collection ? ` in ${collection}` : "";
    const words: Record<DeadLetterAction, [string, string, string]> = {
      retry: [`Retry every unresolved failure${scope}?`, "Each runs through its script again. Labels can't be retried and count as failed.", "Retry all"],
      reindex: [`Re-index every unresolved failure${scope}?`, "HappyView fetches each record again from its data server and indexes it. Labels and account events have no record and count as failed.", "Re-index all"],
      dismiss: [`Dismiss every unresolved failure${scope}?`, "Their events won't be run again.", "Dismiss all"],
    };
    const [title, body, confirm] = words[action];
    everything.querySelector(".hv-dialog-title")!.textContent = title;
    everything.querySelector("[data-slot=body]")!.textContent = body;
    const go = everything.querySelector<HTMLButtonElement>("[data-confirm]")!;
    go.querySelector(".hv-button-body")!.textContent = confirm;
    go.classList.toggle("hv-button--danger", action === "dismiss");
    go.classList.toggle("hv-button--primary", action !== "dismiss");
    openDialog(everything, opener);
  };

  confirming(
    dismissing,
    async () => {
      const target = dismissTarget;
      if ("ids" in target && target.ids.length === 1) {
        await api.dismissDeadLetter(target.ids[0]!);
        toast("Dismissed.");
      } else {
        const said = bulkMessage("dismiss", await api.bulkDeadLetters("dismiss", target));
        toast(said.text, said.failed ? "error" : undefined);
      }
      changed();
    },
    { after: () => (sheet.open ? null : focusToolbar()) },
    signal,
  );
  confirming(
    everything,
    async () => {
      const said = bulkMessage(allAction, await api.bulkDeadLetters(allAction, { all: true, ...(collection ? { collection } : {}) }), collection || undefined);
      toast(said.text, said.failed ? "error" : undefined);
      changed();
    },
    { after: focusToolbar },
    signal,
  );

  const rowActions = (letter: DeadLetter, what: string): HTMLElement[] => {
    const press = (action: Exclude<DeadLetterAction, "dismiss">, label: string) => {
      const pressed = button(
        { size: "sm", "aria-label": `${label} the failure on ${what}`, "data-keep": `dead-${action}-${letter.id}`, "data-needs": "dead-letters:manage", onclick: () => void act(letter, action) },
        label,
      );
      if (busy?.id === letter.id && busy.action === action) loading(pressed, true);
      return pressed;
    };
    const dismiss = button(
      {
        size: "sm",
        variant: "ghost",
        "aria-label": `Dismiss the failure on ${what}`,
        "data-keep": `dead-dismiss-${letter.id}`,
        "data-needs": "dead-letters:manage",
        onclick: (event) => askDismiss({ ids: [letter.id] }, event.currentTarget as HTMLElement),
      },
      "Dismiss",
    );
    dismiss.querySelector(".hv-button-body")!.prepend(icon("close"));
    return [dismiss, canReindex(letter) ? press("reindex", "Re-index") : null, canRetry(letter) ? press("retry", "Retry") : null].filter((part) => part !== null);
  };

  const card = (letter: DeadLetter) => {
    const what = letterTitle(letter);
    const kind = letterKind(letter);
    const check =
      !letter.resolvedAt &&
      h(
        "label",
        { class: "hv-check hv-layered", "data-needs": "dead-letters:manage" },
        h("input", {
          type: "checkbox",
          "aria-label": `Select the failure on ${what}`,
          "data-keep": `dead-select-${letter.id}`,
          checked: selected.has(letter.id),
          onchange: (event: Event) => {
            if ((event.currentTarget as HTMLInputElement).checked) selected.add(letter.id);
            else selected.delete(letter.id);
            drawSelection();
          },
        }),
      );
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
              check,
              h("a", { class: "hv-row-link", href: `${basePath}${corePaths.deadLetter(letter.id)}`, "data-keep": `dead-${letter.id}` }, what),
              kind !== "event" && h("span", { class: "hv-row-kicker" }, letter.action),
            ),
            letter.resolvedAt && badge("resolved", "success"),
          ),
          h(
            "dl",
            { class: "hv-facts" },
            fact("error", h("span", null, letter.error.split("\n")[0]), true),
            kind === "record" ? fact("record", letter.uri ? h("span", { class: "hv-mono hv-break" }, letter.uri) : muted("none")) : letter.did && fact("account", name(letter.did)),
            letter.pluginId && fact("plugin", h("span", { class: "hv-mono" }, letter.pluginId)),
            fact("failed at", stacked(letter.createdAt)),
            fact("attempts", String(letter.attempts)),
          ),
          !letter.resolvedAt && h("div", { class: "hv-row-foot hv-layered" }, rowActions(letter, what)),
        ),
        h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→"),
      ),
    );
  };

  function drawSelection(): void {
    const open = shown().filter((l) => !l.resolvedAt);
    if (open.length === 0) return redraw(selectionSlot, null);
    const picked = open.filter((l) => selected.has(l.id));
    const all = h("input", {
      type: "checkbox",
      "data-keep": "dead-select-all",
      checked: picked.length === open.length,
      onchange: (event: Event) => {
        selected = (event.currentTarget as HTMLInputElement).checked ? new Set(open.map((l) => l.id)) : new Set();
        draw();
      },
    });
    all.indeterminate = picked.length > 0 && picked.length < open.length;
    // Labels can't be retried, and only records re-indexed: when some selected can't be, the button says how many will.
    const press = (action: Exclude<DeadLetterAction, "dismiss">, label: string) => {
      const count = eligible(picked, action).length;
      if (count === 0) return null;
      const pressed = button({ size: "sm", "data-keep": `dead-selected-${action}`, onclick: () => void runSelected(action) }, count < picked.length ? `${label} ${count}` : label);
      if (bulkBusy === action) loading(pressed, true);
      return pressed;
    };
    redraw(selectionSlot, [
      h("label", { class: "hv-check", "data-needs": "dead-letters:manage" }, all, picked.length > 0 ? `${picked.length} selected` : "Select all"),
      picked.length > 0 && [
        press("retry", "Retry"),
        press("reindex", "Re-index"),
        button(
          { size: "sm", variant: "ghost", "data-keep": "dead-selected-dismiss", onclick: (event) => askDismiss({ ids: picked.map((l) => l.id) }, event.currentTarget as HTMLElement) },
          "Dismiss",
        ),
      ],
    ]);
  }

  function draw(): void {
    const loaded = page.get();
    const data = loaded.status === "ready" ? loaded.data : null;
    const seen = data ? data.deadLetters.flatMap((l) => (l.collection ? [l.collection] : [])) : [];
    const options = [...new Set([...records, ...seen, ...(collection ? [collection] : [])])].sort();
    redraw(
      collectionSlot,
      choiceMenu({
        id: "dead-letter-collection",
        fill: false,
        options: [{ value: "", label: "Every collection" }, ...(options.length > 0 ? [{ separator: true } as const] : []), ...options.map((nsid) => ({ value: nsid, label: nsid }))],
        value: collection,
        onSelect: (value) => value !== collection && show({ collection: value, paging: firstPage() }),
      }),
    );
    actionMenu({
      id: "dead-letter-filter",
      label: STATUS_LABELS[status],
      icon: icon("filter"),
      appearance: "icon",
      into: filterMenu,
      items: (["unresolved", "resolved", "all"] as const).map((value) => ({
        label: value[0]!.toUpperCase() + value.slice(1),
        checked: status === value,
        onSelect: () => show({ status: value, paging: firstPage() }),
      })),
    });
    allSlot.hidden = status === "resolved" || !data || !data.deadLetters.some((l) => !l.resolvedAt);
    actionMenu({
      id: "dead-letter-all",
      label: "All unresolved",
      appearance: "button",
      into: allMenu,
      items: [
        { label: "Retry all", onSelect: () => askAll("retry", allMenu.querySelector("button")!) },
        { label: "Re-index all", onSelect: () => askAll("reindex", allMenu.querySelector("button")!) },
        { label: "Dismiss all", tone: "danger", onSelect: () => askAll("dismiss", allMenu.querySelector("button")!) },
      ],
    });
    redraw(
      slot,
      loaded.status === "loading"
        ? skeleton("Loading dead letters…")
        : (pending(loaded, "dead letters", page.reload) ??
            (data && data.deadLetters.length === 0
              ? emptyState(status === "resolved" ? "Nothing resolved yet" : status === "all" ? "No dead letters" : "No unresolved dead letters")
              : data && h("ul", { class: "hv-rows", "aria-label": "Dead letters" }, data.deadLetters.map(card)))),
    );
    drawSelection();
    if (loaded.status !== "loading") memory.drawn();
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
  if (open) deadLetterSheet(sheet, instance, open, askDismiss, signal);
}

/** One dead letter in a sheet over the list: what failed, where, its whole error, and the record it failed on. */
function deadLetterSheet(
  sheet: HTMLDialogElement,
  instance: CoreInstance,
  id: string,
  askDismiss: (target: DeadLetterTarget, opener: HTMLElement) => void,
  signal: AbortSignal,
): void {
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => sheet.querySelector<E>(selector)!;
  const header = $<HTMLElement>(".hv-page-header");
  const body = $<HTMLElement>("[data-slot=body]");
  const name = memberNames(api, signal);
  const detail = resource(() => api.getDeadLetter(id), draw, signal);
  const listPath = `${basePath}${corePaths.scriptsTab("dead-letters")}`;
  let busy: DeadLetterAction | null = null;
  let shownRecord: string | null = null;

  const act = async (action: Exclude<DeadLetterAction, "dismiss">) => {
    if (busy) return;
    busy = action;
    draw();
    try {
      await (action === "retry" ? api.retryDeadLetter(id) : api.reindexDeadLetter(id));
      toast(DONE[action]);
    } catch (cause) {
      toast(failure(action, cause), "error");
    } finally {
      busy = null;
      document.dispatchEvent(new CustomEvent(DEAD_LETTERS_CHANGED));
    }
  };

  const actions = (letter: DeadLetterDetail): HTMLElement[] => {
    if (letter.resolvedAt) return [];
    const press = (action: Exclude<DeadLetterAction, "dismiss">, label: string, variant: "primary" | "secondary") => {
      const pressed = button({ variant, "data-keep": `sheet-${action}`, "data-needs": "dead-letters:manage", onclick: () => void act(action) }, label);
      if (busy === action) loading(pressed, true);
      return pressed;
    };
    return [
      canRetry(letter) ? press("retry", "Retry", "primary") : null,
      canReindex(letter) ? press("reindex", "Re-index", "secondary") : null,
      button(
        {
          variant: "danger",
          "data-keep": "sheet-dismiss",
          "data-needs": "dead-letters:manage",
          onclick: (event) => askDismiss({ ids: [id] }, event.currentTarget as HTMLElement),
        },
        "Dismiss",
      ),
    ].filter((part) => part !== null);
  };
  const script = (letter: DeadLetterDetail): Child => {
    const failed = failedScript(letter);
    if (!failed) return null;
    return "script" in failed
      ? fact("script", h("a", { class: "hv-mono hv-break", href: `${basePath}${corePaths.script(failed.script)}` }, failed.script))
      : fact("scripts", h("a", { class: "hv-mono hv-break", href: `${basePath}${corePaths.lexicon(failed.lexicon, "scripts")}` }, failed.lexicon));
  };

  function draw(): void {
    const loaded = detail.get();
    const waiting = viewState(loaded, "this dead letter", detail.reload);
    header.hidden = body.hidden = waiting !== null;
    redraw($("[data-slot=state]"), waiting ?? staleNotice(loaded, detail.reload));
    redraw($("[data-slot=back]"), loaded.status === "error" && loaded.kind === "not-found" && button({ onclick: () => host().navigate(listPath) }, "All dead letters"));
    if (loaded.status !== "ready") return;
    const letter = loaded.data;
    const kind = letterKind(letter);
    $("[data-slot=title]").textContent = letterTitle(letter);
    $("[data-slot=id]").textContent = `dead letter ${letter.id}`;
    const bar = $<HTMLElement>("[data-slot=actions]");
    const shownActions = actions(letter);
    const held = bar.contains(document.activeElement);
    headerPart(bar, "actions").hidden = shownActions.length === 0;
    redraw(bar, shownActions);
    if (held && !bar.contains(document.activeElement)) (bar.querySelector("button") ?? sheet.querySelector<HTMLElement>("[data-hv-close]"))?.focus();
    redraw(
      $("[data-slot=note]"),
      !letter.resolvedAt && kind === "record" && h("p", { class: "hv-sub" }, "Retry runs its script again on the record it saved. Re-index fetches the record from its data server first."),
    );
    const record = recordOf(letter.uri);
    redraw(
      $("[data-slot=facts]"),
      h(
        "dl",
        { class: "hv-facts" },
        fact("status", letter.resolvedAt ? badge("resolved", "success") : badge("unresolved", "danger")),
        kind === "event" && fact("event", eventLabel(letter.action)!),
        kind !== "event" && fact("action", letter.action),
        kind === "record" &&
          fact(
            "record",
            record && letter.action !== "delete"
              ? h("a", { class: "hv-mono hv-break", href: `${basePath}${corePaths.record(record.collection, record.did, record.rkey)}` }, letter.uri)
              : letter.uri
                ? h("span", { class: "hv-mono hv-break" }, letter.uri)
                : muted("none"),
          ),
        letter.did && fact("account", name(letter.did)),
        script(letter),
        letter.pluginId && fact("plugin", h("a", { class: "hv-mono", href: `${basePath}${corePaths.plugin(letter.pluginId)}` }, letter.pluginId)),
        fact("attempts", String(letter.attempts)),
        fact("failed at", stacked(letter.createdAt)),
        letter.resolvedAt && fact("resolved at", stacked(letter.resolvedAt)),
      ),
    );
    $("[data-slot=error]").textContent = letter.error;
    const next = letter.record === null || letter.record === undefined ? "" : JSON.stringify(letter.record, null, 2);
    if (next !== shownRecord) {
      shownRecord = next;
      redraw($("[data-slot=code]"), next && codeView(next, "Record"));
    }
  }

  document.addEventListener(DEAD_LETTERS_CHANGED, () => detail.reload(), { signal });
  sheet.addEventListener("hv-dialog-close", () => host().returnTo(listPath), { once: true, signal });
  openDialog(sheet);
  requestAnimationFrame(() => sheet.open && !sheet.contains(document.activeElement) && sheet.querySelector<HTMLElement>("[data-hv-close]")?.focus());
  draw();
}
