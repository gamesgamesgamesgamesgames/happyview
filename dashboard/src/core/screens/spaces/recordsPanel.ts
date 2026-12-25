import type { AccessGrant, InspectorStatus, SpaceDetail, SpaceRecord, SpaceRecordPage } from "../../data/types";
import { stacked } from "../../dom/bits";
import { errorWords } from "../../dom/errors";
import { button, emptyState, fact, h, redraw, skeleton, type Child } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { failed, pending, resource, type Resource } from "../../dom/resource";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { viewing } from "../../shell/viewer";
import { handles } from "../../ui/memberName";
import { accessDialog, grantNotice, grantRequired, grantWatch, recordSheet, showTimeLeft, type GrantWatch } from "./access";
import { authorChoices, fixedAuthor } from "./inspector";

const RECORD_PAGE = 20;

/** Says the inspector is off, and where it's switched on for whoever can. */
export function inspectorOff(instance: CoreInstance): HTMLElement {
  return emptyState(
    "The space inspector is off",
    viewing(instance).holds("settings:manage") && h("p", null, "Switch it on in ", h("a", { href: `${instance.basePath}${corePaths.general("feature-flags")}` }, "General › Additional Features"), "."),
  );
}

/** Asks for access in place of what it would show, with the reason it's needed. */
export function accessNeeded(title: string, body: string, request: (opener: HTMLElement) => void): HTMLElement {
  const state = emptyState(title, h("p", null, body));
  state.append(h("div", { class: "hv-state-action" }, button({ variant: "primary", onclick: (event) => request(event.currentTarget as HTMLElement) }, "Request access")));
  return state;
}

export const grantFailed = (error: unknown, retry: () => void) => {
  const state = emptyState("Couldn't check your access", h("p", null, errorWords(error)));
  state.append(h("div", { class: "hv-state-action" }, button({ onclick: retry }, "Try again")));
  return state;
};

/** A record as a row: its key opens it in the sheet. */
export const recordRow = (record: SpaceRecord, facts: Child[], open: (opener: HTMLElement) => void) =>
  h(
    "li",
    null,
    h(
      "article",
      { class: "hv-row" },
      h(
        "div",
        { class: "hv-row-main" },
        h("div", { class: "hv-row-head" }, h("h3", { class: "hv-row-title" }, h("button", { type: "button", class: "hv-row-button hv-mono", onclick: (event: Event) => open(event.currentTarget as HTMLElement) }, record.rkey))),
        h("dl", { class: "hv-facts" }, facts),
      ),
      h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→"),
    ),
  );

/**
 * A space's records (the inspector), read only under an access grant: for
 * this space, or for an account that's a member or wrote here. Without one,
 * it asks for access. Changing the grant starts the records over, since
 * what was read belongs to the old one.
 */
export function recordsPanel(panel: HTMLElement, root: HTMLElement, instance: CoreInstance, detail: SpaceDetail, name: (did: string) => Node, signal: AbortSignal): void {
  const { api, basePath } = instance;
  const id = detail.space.id;
  const members = detail.members.map((m) => m.did);
  const ask = accessDialog(root.querySelector<HTMLDialogElement>("#space-access")!, api, signal);
  const open = recordSheet(root.querySelector<HTMLDialogElement>("#space-record")!, { api, basePath, name, copy: root.querySelector<HTMLTemplateElement>("template[data-copy]")! }, signal);
  const handleOf = handles(api);
  const known = new Map<string, string>();
  const inspector = resource(() => api.getInspector(), draw, signal);
  let access: GrantWatch | undefined;
  let shown: AccessGrant | null | undefined;
  let collection = "";
  let author = "";
  let paging: Paging = firstPage();
  let page: Resource<SpaceRecordPage> | undefined;
  let run: AbortController | undefined;
  signal.addEventListener("abort", () => run?.abort());
  const slots = { controls: h("div", { class: "hv-toolbar-end" }), list: h("div", { class: "hv-slot" }), pager: h("div", { class: "hv-slot" }) };

  const load = () => {
    run?.abort();
    run = new AbortController();
    const query = { collection: collection || undefined, repo: author || undefined, cursor: currentCursor(paging), limit: RECORD_PAGE };
    const watch = access!;
    page = resource(
      () =>
        api.listSpaceRecords(id, query).catch((cause: unknown) => {
          if (grantRequired(cause)) queueMicrotask(() => watch.drop());
          throw cause;
        }),
      drawRecords,
      run.signal,
    );
    drawRecords();
  };

  const request = (opener: HTMLElement, status: InspectorStatus) =>
    ask(opener, {
      inspector: status,
      options: [
        { scope: "space", target: id, label: "This space: every record and blob, from every author" },
        ...members.map((did) => ({ scope: "account" as const, target: did, label: ["One account, in every space: ", name(did)] })),
      ],
      onGranted: (grant) => access!.set(grant),
    });

  function draw(): void {
    const status = inspector.get();
    if (status.status !== "ready") return redraw(panel, pending(status, "the inspector", inspector.reload));
    if (!status.data.enabled) return redraw(panel, inspectorOff(instance));
    access ??= grantWatch(() => api.getSpaceAccess(id), { changed: draw, tick: (left) => showTimeLeft(panel, left) }, signal);
    const state = access.get();
    if (state.status !== "ready") {
      shown = undefined;
      return redraw(panel, state.status === "loading" ? skeleton("Checking your access…", 3) : grantFailed(state.error, access.reload));
    }
    const grant = state.grant;
    if (shown !== undefined && grant?.id === shown?.id) return;
    shown = grant;
    run?.abort();
    page = undefined;
    paging = firstPage();
    collection = "";
    author = fixedAuthor(grant) ?? "";
    if (!grant) {
      return redraw(
        panel,
        accessNeeded("This space is private to its members", "To read its records, request access and give a reason. Access expires, and the reason and every read are logged.", (opener) => request(opener, status.data)),
      );
    }
    redraw(panel, [
      grantNotice(grant, name, () => access!.end(api)),
      h("div", { class: "hv-toolbar" }, slots.controls),
      slots.list,
      slots.pager,
    ]);
    for (const did of authorChoices(members, grant)) {
      if (known.has(did)) continue;
      void handleOf(did).then((handle) => {
        if (!handle || signal.aborted) return;
        known.set(did, handle);
        controls();
      });
    }
    controls();
    load();
  }

  function controls(): void {
    if (!shown) return;
    const authors = authorChoices(members, shown);
    redraw(slots.controls, [
      choiceMenu({
        id: "space-records-collection",
        fill: false,
        options: [{ value: "", label: "Every collection" }, ...(detail.collections.length > 0 ? [{ separator: true } as const] : []), ...detail.collections.map((c) => ({ value: c.collection, label: c.collection }))],
        value: collection,
        onSelect: (value) => {
          if (value === collection) return;
          collection = value;
          paging = firstPage();
          controls();
          load();
        },
      }),
      choiceMenu({
        id: "space-records-author",
        fill: false,
        disabled: shown.scope === "account",
        options: [{ value: "", label: "Every author" }, ...(authors.length > 0 ? [{ separator: true } as const] : []), ...authors.map((did) => ({ value: did, label: known.has(did) ? `@${known.get(did)}` : did }))],
        value: author,
        onSelect: (value) => {
          if (value === author) return;
          author = value;
          paging = firstPage();
          controls();
          load();
        },
      }),
    ]);
  }

  function drawRecords(): void {
    const loaded = page?.get();
    if (!loaded || loaded.status === "loading") {
      redraw(slots.list, skeleton("Loading records…", 6));
      return redraw(slots.pager, null);
    }
    if (loaded.status === "error") {
      redraw(slots.list, failed("records", loaded, page!.reload));
      return redraw(slots.pager, null);
    }
    const { records, cursor } = loaded.data;
    redraw(
      slots.list,
      records.length === 0
        ? emptyState(collection || author ? "No records match" : "No records yet")
        : h(
            "ul",
            { class: "hv-rows", "aria-label": "Records" },
            records.map((record) =>
              recordRow(record, [fact("author", name(record.did)), fact("collection", h("span", { class: "hv-mono" }, record.collection)), fact("indexed at", stacked(record.indexedAt))], (opener) => open(record, id, opener)),
            ),
          ),
    );
    redraw(
      slots.pager,
      pager({
        label: "Record pages",
        index: pageIndex(paging),
        pageSize: RECORD_PAGE,
        shown: records.length,
        hasNext: Boolean(cursor),
        onPrevious: () => ((paging = previousPage(paging)), load()),
        onNext: () => cursor && ((paging = nextPage(paging, cursor)), load()),
      }),
    );
  }

  draw();
}
