import { openDialog } from "@happyview/design-system/behaviors";
import { confirmAccount } from "../../data/actors";
import type { AdminApi } from "../../data/api";
import type { RetiredSpace, RetiredSpaces, SpaceConversion, SpacePage } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { host } from "../../dom/host";
import { button, emptyState, fact, h, loading, redraw, skeleton } from "../../dom/h";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { failed, resource, type Resource } from "../../dom/resource";
import { corePaths } from "../../routes";
import { onInstance } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { memberNames } from "../../ui/memberName";
import { toast } from "../../ui/toasts";
import { CONVERSIONS, conversionBody, namedApps, ruleWords } from "./inspector";

const SPACE_PAGE = 25;

/**
 * The Convert dialog: which policy, what it costs, and, where the space's
 * rules name two managing apps, the one a managedspace keeps.
 */
function converter(dialog: HTMLDialogElement, api: AdminApi, converted: () => void, signal: AbortSignal) {
  const confirm = dialog.querySelector<HTMLButtonElement>("[data-confirm]")!;
  const appSet = dialog.querySelector<HTMLFieldSetElement>("[data-slot=apps]")!;
  let target: { space: RetiredSpace; to: SpaceConversion; apps: string[] } | undefined;
  let app: string | undefined;
  confirming(
    dialog,
    async () => {
      const { space, to, apps } = target!;
      const { droppedAllowedApps } = await api.convertSpace(space.id, to, apps.length > 1 ? app : undefined);
      const dropped = droppedAllowedApps?.length ?? 0;
      toast(dropped > 0 ? `${CONVERSIONS[to].done} Its app allow list (${dropped} ${dropped === 1 ? "app" : "apps"}) was dropped.` : CONVERSIONS[to].done);
      converted();
    },
    { ready: () => !target || target.apps.length < 2 || target.to === "memberspace" || app !== undefined },
    signal,
  );
  return (opener: HTMLElement, space: RetiredSpace, to: SpaceConversion) => {
    const apps = namedApps([space.readPolicy, space.writePolicy]);
    target = { space, to, apps };
    app = undefined;
    dialog.querySelector(".hv-dialog-title")!.textContent = CONVERSIONS[to].title;
    dialog.querySelector("[data-slot=body]")!.textContent = conversionBody(space, to);
    confirm.querySelector(".hv-button-body > span:last-child")!.textContent = CONVERSIONS[to].label;
    confirm.classList.toggle("hv-button--danger", to === "managedspace");
    confirm.classList.toggle("hv-button--primary", to !== "managedspace");
    appSet.hidden = to !== "managedspace" || apps.length < 2;
    redraw(
      appSet.querySelector("[data-slot=app-list]")!,
      apps.map((name, i) => {
        const id = `space-convert-app-${i}`;
        return h(
          "div",
          { class: "hv-choice" },
          h("input", { type: "radio", id, name: "space-convert-app", onchange: () => ((app = name), dialog.dispatchEvent(new Event("input"))) }),
          h("span", { class: "hv-choice-text" }, h("label", { for: id, class: "hv-setting-label hv-mono hv-break" }, name)),
        );
      }),
    );
    openDialog(dialog, opener);
  };
}

/** Spaces in a policy shape that no longer exists, with a way to convert each for whoever may. */
function retiredNotice(retired: RetiredSpaces, basePath: string, convert: ((opener: HTMLElement, space: RetiredSpace, to: SpaceConversion) => void) | null): HTMLElement | null {
  if (retired.count === 0) return null;
  return h(
    "section",
    { class: "hv-notice hv-banner", "data-tone": "warning", "aria-label": "Retired space policies" },
    h("p", null, h("strong", null, retired.count === 1 ? "1 space uses a retired policy shape" : `${retired.count} spaces use a retired policy shape`)),
    h(
      "p",
      null,
      "Each one pairs a managing app with a member list or an app allow list, which no space policy describes. Where the managing app's rule applies, to reads or to writes, its members no longer have direct access; it goes through the managing app's decision instead. A managing app that doesn't answer this instance's access checks leaves those members with no access until the space is converted. Convert each one to a memberspace or a managedspace.",
    ),
    retired.spaces
      ? h(
          "ul",
          { class: "hv-plain-list hv-stack" },
          retired.spaces.map((space) =>
            h(
              "li",
              null,
              h("a", { class: "hv-mono hv-break", href: `${basePath}${corePaths.space(space.id)}` }, space.uri),
              h("p", { class: "hv-sub" }, `Reads: ${ruleWords(space.readPolicy)}. Writes: ${ruleWords(space.writePolicy)}.${space.allowedApps ? ` Apps: ${space.allowedApps.length} allowed.` : ""}`),
              convert &&
                h(
                  "div",
                  { class: "hv-section-actions" },
                  (Object.keys(CONVERSIONS) as SpaceConversion[]).map((to) => button({ size: "sm", onclick: (event) => convert(event.currentTarget as HTMLElement, space, to) }, CONVERSIONS[to].label)),
                ),
            ),
          ),
        )
      : h("p", { class: "hv-sub" }, "The server log names each one at startup. Turn the space inspector on to list them here."),
  );
}

/** Data › Spaces: every space on the instance, newest first (GET /admin/spaces), a page at a time. */
onInstance("[data-screen=spaces]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const slot = $<HTMLElement>("[data-slot=list]");
  const retiredSlot = $<HTMLElement>("[data-slot=retired]");
  const toolbar = $<HTMLElement>("[data-slot=toolbar]");
  const name = memberNames(api, signal);
  let paging: Paging = firstPage();
  let page: Resource<SpacePage>;
  const load = () => {
    const cursor = currentCursor(paging);
    page = resource(() => api.listSpaces({ cursor, limit: SPACE_PAGE }), draw, signal);
    draw();
  };
  const retired = resource(() => api.listRetiredSpaces(), drawRetired, signal);
  const convert = viewing(instance).holds("spaces:update")
    ? converter(
        $<HTMLDialogElement>("#space-convert"),
        api,
        () => {
          retired.reload();
          load();
        },
        signal,
      )
    : null;

  function drawRetired(): void {
    const loaded = retired.get();
    redraw(retiredSlot, loaded.status === "ready" ? retiredNotice(loaded.data, basePath, convert) : null);
  }

  const form = $<HTMLFormElement>("form[data-account]");
  const typed = form.querySelector<HTMLInputElement>("input")!;
  const error = $<HTMLElement>("[data-slot=account-error]");
  const go = form.querySelector<HTMLButtonElement>("button[type=submit]")!;
  let submitted = 0;
  form.addEventListener(
    "submit",
    async (event) => {
      event.preventDefault();
      const value = typed.value.trim();
      if (!value) return;
      error.hidden = true;
      if (value.startsWith("did:")) return host().navigate(`${basePath}${corePaths.spaceAccount(value)}`);
      const mine = ++submitted;
      const current = () => mine === submitted && !signal.aborted;
      loading(go, true);
      try {
        const did = await confirmAccount(api, value);
        if (current()) host().navigate(`${basePath}${corePaths.spaceAccount(did)}`);
      } catch (cause) {
        if (!current()) return;
        error.textContent = cause instanceof Error ? cause.message : "That handle didn't resolve.";
        error.hidden = false;
      } finally {
        if (current()) loading(go, false);
      }
    },
    { signal },
  );

  function draw(): void {
    const state = page.get();
    toolbar.hidden = state.status !== "ready" || Boolean(state.data.unavailable);
    if (state.status === "loading") return redraw(slot, skeleton("Loading spaces…"));
    if (state.status === "error") return redraw(slot, failed("spaces", state, page.reload));
    const { spaces, cursor, unavailable } = state.data;
    // Say where it's switched on.
    if (unavailable) {
      return redraw(
        slot,
        emptyState(
          unavailable,
          h("p", null, "Spaces and their inspector are switched on in ", h("a", { href: `${basePath}${corePaths.general("feature-flags")}` }, "General › Additional Features"), "."),
        ),
      );
    }
    if (spaces.length === 0) return redraw(slot, emptyState("No spaces yet"));
    redraw(slot, [
      h(
        "ul",
        { class: "hv-rows", "data-wide": "grid", "aria-label": "Spaces" },
        spaces.map((space) =>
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
                  { class: "hv-row-head hv-row-head--badge" },
                  h(
                    "h2",
                    { class: "hv-row-title" },
                    h("a", { class: "hv-row-link", href: `${basePath}${corePaths.space(space.id)}` }, space.name ?? space.key),
                    h("span", { class: "hv-row-kicker hv-mono" }, space.uri),
                  ),
                  badge(space.type),
                ),
                space.description && h("p", { class: "hv-sub" }, space.description),
                h("dl", { class: "hv-facts" }, fact("created by", name(space.creatorDid)), fact("created at", stacked(space.createdAt)), fact("updated at", stacked(space.updatedAt))),
              ),
              h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→"),
            ),
          ),
        ),
      ),
      pager({
        label: "Space pages",
        index: pageIndex(paging),
        pageSize: SPACE_PAGE,
        shown: spaces.length,
        hasNext: Boolean(cursor),
        onPrevious: () => ((paging = previousPage(paging)), load()),
        onNext: () => cursor && ((paging = nextPage(paging, cursor)), load()),
      }),
    ]);
  }
  load();
});
