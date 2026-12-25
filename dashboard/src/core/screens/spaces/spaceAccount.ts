import type { AccessGrant, AccountSpace, AccountSpaceRecord, SpaceRecordPage } from "../../data/types";
import { stacked } from "../../dom/bits";
import { copyButton } from "../../dom/copy";
import { policy } from "../../dom/host";
import { emptyState, fact, h, redraw, skeleton } from "../../dom/h";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { failed, pending, resource, type Resource } from "../../dom/resource";
import { formatCount } from "../../format";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { handles, memberNames } from "../../ui/memberName";
import { accessDialog, grantNotice, grantRequired, grantWatch, recordSheet, showTimeLeft, type GrantWatch } from "./access";
import { readsUnderGrants } from "./inspector";
import { accessNeeded, grantFailed, inspectorOff, recordRow } from "./recordsPanel";

const RECORD_PAGE = 20;

/**
 * An account in spaces (`/spaces/accounts/{did}`): the spaces it's a member
 * of or wrote in, and, under an account grant, its records across them.
 */
onInstance("[data-screen=space-account]", (root, instance, signal) => {
  const route = resolveCoreRoute(relativePath(instance));
  root.hidden = route.screen !== "space-account";
  if (route.screen !== "space-account") return;
  const { did } = route;
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const name = memberNames(api, signal);
  const copy = $<HTMLTemplateElement>("template[data-copy]");
  const title = $<HTMLElement>("[data-slot=title]");
  title.textContent = "Account";
  void handles(api)(did).then((handle) => handle && !signal.aborted && (title.textContent = `@${handle}`));
  $("[data-slot=did]").textContent = did;
  redraw($("[data-slot=copy]"), copyButton(copy, did, "Copy DID"));
  const spacesSlot = $<HTMLElement>("[data-slot=spaces]");
  const recordsSlot = $<HTMLElement>("[data-slot=records]");
  const inspects = readsUnderGrants(viewing(instance).holds, policy());
  recordsSlot.closest("section")!.hidden = !inspects;
  const ask = accessDialog($<HTMLDialogElement>("#account-access"), api, signal);
  const open = recordSheet($<HTMLDialogElement>("#account-record"), { api, basePath, name, copy }, signal);

  let spaces: Resource<AccountSpace[]> | undefined;
  let access: GrantWatch | undefined;
  let shown: AccessGrant | null | undefined;
  let paging: Paging = firstPage();
  let page: Resource<SpaceRecordPage<AccountSpaceRecord>> | undefined;
  let run: AbortController | undefined;
  signal.addEventListener("abort", () => run?.abort());
  const list = h("div", { class: "hv-slot" });
  const pagerSlot = h("div", { class: "hv-slot" });
  const inspector = resource(() => api.getInspector(), draw, signal);

  function draw(): void {
    const status = inspector.get();
    if (status.status !== "ready") {
      redraw(spacesSlot, pending(status, "the inspector", inspector.reload));
      return redraw(recordsSlot, null);
    }
    if (!status.data.enabled) {
      redraw(spacesSlot, inspectorOff(instance));
      return redraw(recordsSlot, null);
    }
    spaces ??= resource(() => api.listAccountSpaces(did), drawSpaces, signal);
    drawSpaces();
    if (!inspects) return;
    access ??= grantWatch(() => api.getAccountAccess(did), { changed: draw, tick: (left) => showTimeLeft(recordsSlot, left) }, signal);
    const state = access.get();
    if (state.status !== "ready") {
      shown = undefined;
      return redraw(recordsSlot, state.status === "loading" ? skeleton("Checking your access…", 3) : grantFailed(state.error, access.reload));
    }
    const grant = state.grant;
    if (shown !== undefined && grant?.id === shown?.id) return;
    shown = grant;
    run?.abort();
    page = undefined;
    paging = firstPage();
    if (!grant) {
      return redraw(
        recordsSlot,
        accessNeeded("This account's records are private", "To read its records across spaces, request access and give a reason. Access expires, and the reason and every read are logged.", (opener) =>
          ask(opener, { inspector: status.data, options: [{ scope: "account", target: did, label: ["This account, in every space: ", name(did)] }], onGranted: (granted) => access!.set(granted) }),
        ),
      );
    }
    redraw(recordsSlot, [grantNotice(grant, name, () => access!.end(api)), list, pagerSlot]);
    load();
  }

  function drawSpaces(): void {
    const loaded = spaces!.get();
    if (loaded.status !== "ready") return redraw(spacesSlot, pending(loaded, "spaces", spaces!.reload, 3));
    redraw(
      spacesSlot,
      loaded.data.length === 0
        ? h("p", { class: "hv-sub" }, "None.")
        : loaded.data.map(({ space, recordCount }) =>
            h(
              "div",
              { class: "hv-setting" },
              h("span", { class: "hv-setting-text" }, h("a", { class: "hv-setting-label", href: `${basePath}${corePaths.space(space.id)}` }, space.name ?? space.key), h("span", { class: "hv-sub hv-mono hv-break" }, space.uri)),
              h("span", { class: "hv-setting-value hv-num" }, `${formatCount(recordCount)} ${recordCount === 1 ? "record" : "records"}`),
            ),
          ),
    );
  }

  const load = () => {
    run?.abort();
    run = new AbortController();
    const query = { cursor: currentCursor(paging), limit: RECORD_PAGE };
    const watch = access!;
    page = resource(
      () =>
        api.listAccountSpaceRecords(did, query).catch((cause: unknown) => {
          if (grantRequired(cause)) queueMicrotask(() => watch.drop());
          throw cause;
        }),
      drawRecords,
      run.signal,
    );
    drawRecords();
  };

  function drawRecords(): void {
    const loaded = page?.get();
    if (!loaded || loaded.status !== "ready") {
      redraw(list, !loaded || loaded.status === "loading" ? skeleton("Loading records…", 6) : failed("records", loaded, page!.reload));
      return redraw(pagerSlot, null);
    }
    const { records, cursor } = loaded.data;
    redraw(
      list,
      records.length === 0
        ? emptyState("No records")
        : h(
            "ul",
            { class: "hv-rows", "aria-label": "Records" },
            records.map((record) =>
              recordRow(
                record,
                [fact("space", h("a", { class: "hv-mono hv-break hv-row-facts-layer", href: `${basePath}${corePaths.space(record.spaceId)}` }, record.spaceUri), true), fact("collection", h("span", { class: "hv-mono" }, record.collection)), fact("indexed at", stacked(record.indexedAt))],
                (opener) => open(record, record.spaceId, opener),
              ),
            ),
          ),
    );
    redraw(
      pagerSlot,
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
});
