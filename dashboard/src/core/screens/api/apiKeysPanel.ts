import { formatCount } from "../../format";
import { openDialog } from "@happyview/design-system/behaviors";
import type { AdminApiKey, Permission } from "../../data/types";
import { badge, stacked, stackedTable, timestamp } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { button, emptyState, fact, h, redraw, skeleton } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { loadMore, pagedList } from "../../dom/paged";
import { pending, resource } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { listing } from "../../ui/listing";
import { applyList } from "@happyview/design-system/behaviors";
import { permissionPicker, type Picker } from "../../ui/picker";
import { resolveViewer } from "../team/viewer";
import { focusToolbar } from "../toolbar";
import { FALLBACK_PERMISSIONS, KEY_SORTS, keyFilters, keyQuery, matchesKey } from "./rules";

const muted = (text: string) => h("span", { class: "hv-muted" }, text);
const status = (key: AdminApiKey) => badge(key.revokedAt ? "revoked" : "active", key.revokedAt ? "neutral" : "success");

/**
 * The signed-in admin's own API keys (GET /admin/api-keys), with create and
 * revoke. A new key's secret is shown once, in its dialog, and is gone once
 * that dialog closes. Search, sort, and filter are the instance's once
 * there's more than a page (HAP-623).
 */
export function apiKeysPanel(panel: HTMLElement, root: HTMLElement, { api, basePath, viewerDid }: CoreInstance, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const within = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const searchSlot = within<HTMLElement>("[data-slot=search]");
  const search = within<HTMLInputElement>("[data-hv-search] input");
  const controlsSlot = within<HTMLElement>("[data-slot=controls]");
  const viewSlot = within<HTMLElement>("[data-slot=view]");
  const create = within<HTMLButtonElement>("[data-action=create]");
  const filterPanel = within<HTMLElement>("#key-filters");
  const slot = within<HTMLElement>("[data-slot=list]");
  const moreSlot = within<HTMLElement>("[data-slot=more]");
  const sheet = $<HTMLDialogElement>("#api-key-sheet");
  const creating = $<HTMLDialogElement>("#api-key-create");
  const made = $<HTMLDialogElement>("#api-key-secret");
  const revoking = $<HTMLDialogElement>("#api-key-revoke");
  const copy = $<HTMLTemplateElement>("template[data-copy]");
  const name = $<HTMLInputElement>("#api-key-name");
  const unknownNote = creating.querySelector<HTMLElement>("[data-slot=unknown]")!;
  const pickerLoading = creating.querySelector<HTMLElement>("[data-slot=loading]")!;
  const pickerSlot = creating.querySelector<HTMLElement>("[data-slot=picker]")!;
  const tableShown = () => viewSlot.querySelector<HTMLElement>("[data-hv-view-toggle]")?.dataset.view === "table";
  const team = resource(
    () => api.listTeam(),
    () => seed(),
    signal,
  );

  let query = "";
  let showingId: string | null = null;
  let revokeFor: AdminApiKey | null = null;
  let permissionShape = "";
  let catalog: Permission[] | null = null;
  let picker: Picker | null = null;
  let pickerRun: AbortController | null = null;

  const controls = listing(
    panel,
    "key",
    { sort: "created", descending: true, filters: {} },
    (state) => {
      paging.ask(keyQuery(query, state));
      draw();
    },
    signal,
  );
  const paging = pagedList(
    (q) => api.pageApiKeys(q),
    keyQuery("", controls.get()),
    () => draw(),
    signal,
    { basePath, key: "api-keys" },
  );

  search.addEventListener(
    "input",
    () => {
      query = search.value;
      paging.ask(keyQuery(query, controls.get()));
      draw();
    },
    { signal },
  );
  viewSlot.addEventListener("hv-view-change", () => draw(), { signal });

  const loaded = () => {
    const state = paging.get();
    return state.status === "ready" ? state.data : [];
  };
  const showing = () => loaded().find((k) => k.id === showingId) ?? null;

  const open = (key: AdminApiKey, event: Event) => {
    showingId = key.id;
    drawSheet();
    openDialog(sheet, event.currentTarget as HTMLElement);
  };
  const revokeButton = (key: AdminApiKey, where: string) =>
    !key.revokedAt &&
    button(
      {
        variant: "danger",
        "aria-label": `Revoke ${key.name}`,
        "data-keep": `${where}-revoke-${key.id}`,
        "data-needs": "api-keys:delete",
        onclick: (event) => {
          revokeFor = key;
          revoking.querySelector(".hv-dialog-title")!.textContent = `Revoke ${key.name}?`;
          openDialog(revoking, event.currentTarget as HTMLElement);
        },
      },
      "Revoke",
    );

  const table = (keys: AdminApiKey[]) =>
    h(
      "div",
      { class: "hv-table-wrap" },
      stackedTable(h(
        "table",
        { class: "hv-table" },
        h("caption", { class: "hv-visually-hidden" }, "API keys"),
        h(
          "thead",
          null,
          h(
            "tr",
            null,
            ["name", "status", "key", "permissions", "last used", "created"].map((column) => h("th", { scope: "col" }, column)),
          ),
        ),
        h(
          "tbody",
          null,
          keys.map((key) =>
            h(
              "tr",
              { "data-muted": key.revokedAt ? "true" : undefined },
              h(
                "th",
                { scope: "row" },
                h("button", { type: "button", class: "hv-cell-button", "data-keep": `key-open-${key.id}`, onclick: (event) => open(key, event) }, key.name),
              ),
              h("td", null, status(key)),
              h("td", { class: "hv-mono" }, `${key.prefix}…`),
              h("td", null, formatCount(key.permissions.length)),
              h("td", null, key.lastUsedAt ? timestamp(key.lastUsedAt) : muted("never")),
              h("td", null, timestamp(key.createdAt)),
            ),
          ),
        ),
      )),
    );

  const cards = (keys: AdminApiKey[]) =>
    h(
      "ul",
      { class: "hv-rows", "data-wide": "grid", "aria-label": "API keys" },
      keys.map((key) => {
        const revoke = revokeButton(key, "row");
        return h(
          "li",
          null,
          h(
            "article",
            { class: "hv-row", "data-muted": key.revokedAt ? "true" : undefined },
            h(
              "div",
              { class: "hv-row-main" },
              h(
                "div",
                { class: "hv-row-head" },
                h(
                  "h2",
                  { class: "hv-row-title" },
                  h("button", { type: "button", class: "hv-row-button", "data-keep": `key-card-${key.id}`, onclick: (event) => open(key, event) }, key.name),
                ),
                h("span", { class: "hv-inline" }, status(key)),
              ),
              h(
                "dl",
                { class: "hv-facts" },
                fact("key", `${key.prefix}…`),
                fact("permissions", formatCount(key.permissions.length)),
                fact("last used", key.lastUsedAt ? stacked(key.lastUsedAt) : muted("never")),
                fact("created at", stacked(key.createdAt)),
              ),
              revoke && h("div", { class: "hv-row-foot" }, revoke),
            ),
          ),
        );
      }),
    );

  const clearAll = () => {
    query = "";
    search.value = "";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    controls.set({ ...controls.get(), filters: {} });
    paging.ask(keyQuery("", controls.get()));
    draw();
  };

  /** The permission filter offers what the loaded keys hold, and the one chosen. */
  const permissionMenu = (options: { value: string; label: string }[]) => {
    const shape = JSON.stringify(options);
    if (shape === permissionShape) return;
    permissionShape = shape;
    const menu = choiceMenu({
      id: "key-filters-permission",
      labelledby: "key-filters-permission-label",
      options: [{ value: "", label: "Any" }, ...options],
      value: controls.get().filters.permission?.choice ?? "",
      onSelect: () => {},
    });
    menu.dataset.filter = "permission";
    filterPanel.querySelector("[data-filter=permission]")!.replaceWith(menu);
    controls.set(controls.get());
  };

  function draw(): void {
    const state = paging.get();
    const keys = loaded();
    const empty = paging.empty();
    const defs = keyFilters(keys, controls.get().filters.permission?.choice);
    const permission = defs.find((def) => def.id === "permission");
    if (permission?.kind === "choice") permissionMenu(permission.options);
    const filters = paging.paged() ? defs.filter((def) => def.kind === "choice") : defs;
    for (const range of filterPanel.querySelectorAll<HTMLElement>("fieldset")) range.hidden = paging.paged();
    searchSlot.hidden = empty;
    controlsSlot.hidden = empty;
    create.hidden = state.status === "error";
    viewSlot.hidden = state.status !== "ready" || empty;
    const shown = paging.paged()
      ? keys
      : applyList(
          keys.filter((k) => matchesKey(k, query)),
          controls.get(),
          KEY_SORTS,
          filters,
          (a, b) => b.createdAt.localeCompare(a.createdAt),
        );
    redraw(
      slot,
      state.status === "loading"
        ? skeleton("Loading keys…", 3)
        : (pending(state, "keys", paging.reload, 3) ??
            (empty
              ? emptyState("No API keys yet")
              : shown.length === 0
                ? h(
                    "div",
                    { class: "hv-state hv-state--empty" },
                    h("h2", { class: "hv-state-title" }, "No API keys match"),
                    h("div", { class: "hv-state-action" }, button({ onclick: clearAll }, "Clear filters")),
                  )
                : tableShown()
                  ? table(shown)
                  : cards(shown))),
    );
    redraw(moreSlot, loadMore(paging, "key-more"));
    if (sheet.open) drawSheet();
  }

  function drawSheet(): void {
    const key = showing();
    sheet.querySelector(".hv-dialog-title")!.textContent = key?.name ?? "API key";
    redraw(sheet.querySelector("[data-slot=actions]")!, key && revokeButton(key, "sheet"));
    redraw(
      sheet.querySelector("[data-slot=body]")!,
      key &&
        h(
          "dl",
          { class: "hv-facts hv-facts--two" },
          fact("status", status(key)),
          fact("key", `${key.prefix}…`),
          fact("last used", key.lastUsedAt ? stacked(key.lastUsedAt) : muted("never")),
          fact("created at", stacked(key.createdAt)),
          key.revokedAt && fact("revoked at", stacked(key.revokedAt)),
          fact(
            "permissions",
            h(
              "span",
              { class: "hv-inline" },
              key.permissions.map((p) => badge(p)),
            ),
            true,
          ),
        ),
    );
  }
  sheet.addEventListener("hv-dialog-close", () => (showingId = null), { signal });

  /** What the creator holds is chosen to start: a key never has more than its maker. */
  function seed(): void {
    const viewer = resolveViewer(team.get(), viewerDid);
    if (!catalog || picker || !pickerRun || !viewer.ready) return;
    unknownNote.hidden = !viewer.unknown;
    picker = permissionPicker(pickerSlot.querySelector("[data-permission-picker]")!, { catalog, grantable: viewer.holds }, pickerRun.signal);
    picker.set(new Set(catalog.filter((p) => viewer.holds(p.key)).map((p) => p.key)));
    redraw(pickerLoading, null);
    pickerSlot.hidden = false;
  }

  create.addEventListener(
    "click",
    () => {
      const run = new AbortController();
      pickerRun = run;
      signal.addEventListener("abort", () => run.abort(), { signal: run.signal });
      catalog = null;
      picker = null;
      unknownNote.hidden = true;
      pickerSlot.hidden = true;
      redraw(pickerLoading, skeleton("Loading permissions…", 2));
      openDialog(creating, create);
      void api
        .listPermissions()
        .catch(() => FALLBACK_PERMISSIONS)
        .then((list) => {
          if (run.signal.aborted) return;
          catalog = list;
          seed();
        });
    },
    { signal },
  );
  creating.addEventListener(
    "hv-dialog-close",
    () => {
      pickerRun?.abort();
      pickerRun = null;
      picker = null;
    },
    { signal },
  );
  confirming(
    creating,
    async () => {
      if (!name.value.trim()) throw new Error("Name the key.");
      const chosen = picker?.get() ?? new Set<string>();
      if (chosen.size === 0) throw new Error("Give it at least one permission.");
      const created = await api.createApiKey(name.value.trim(), [...chosen]);
      redraw(
        made.querySelector("[data-slot=secret]")!,
        h("p", { class: "hv-secret" }, h("span", null, created.secret), copyButton(copy, created.secret, "Copy the key")),
      );
      creating.addEventListener("hv-dialog-close", () => openDialog(made), { once: true, signal });
      paging.reload();
    },
    {},
    signal,
  );

  made.setAttribute("aria-describedby", "api-key-secret-note");
  made.addEventListener("hv-dialog-close", () => redraw(made.querySelector("[data-slot=secret]")!, null), { signal });

  confirming(
    revoking,
    async () => {
      if (!revokeFor) return;
      await api.revokeApiKey(revokeFor.id);
      if (sheet.open) sheet.close();
      paging.reload();
    },
    { after: focusToolbar },
    signal,
  );

  draw();
}
