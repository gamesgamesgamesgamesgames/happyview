import { openDialog } from "@happyview/design-system/behaviors";
import type { ApiClient, ApiClientPatch, RateLimit } from "../../data/types";
import { badge, stacked, stackedTable, timestamp } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { identity, switchRow } from "../../dom/controls";
import { copyButton } from "../../dom/copy";
import { atCap, errorWords, upgradeLink } from "../../dom/errors";
import { button, emptyState, fact, frag, h, loading, redraw, skeleton } from "../../dom/h";
import { policy } from "../../dom/host";
import { actionMenu, type ActionEntry } from "../../dom/menu";
import { loadMore, pagedList } from "../../dom/paged";
import { pending, resource } from "../../dom/resource";
import { formatCount } from "../../format";
import type { CoreInstance } from "../../shell/instance";
import { listField } from "../../ui/listField";
import { listing } from "../../ui/listing";
import { applyList } from "@happyview/design-system/behaviors";
import { splitList } from "../splitList";
import { viewing } from "../../shell/viewer";
import { resolveViewer } from "../team/viewer";
import { focusToolbar } from "../toolbar";
import {
  BLANK_CLIENT,
  CLIENT_FILTERS,
  CLIENT_SORTS,
  CLIENT_VIEW_LABELS,
  clientProblem,
  clientQuery,
  clientViews,
  CONSENT_LABEL,
  editsOrigins,
  formFrom,
  matchesClient,
  PKCE_DOCS,
  rateLimitLine,
  rateLimitOf,
  redirectRows,
  sameLimit,
  type ClientForm,
  type ClientView,
} from "./clientRules";
import { credentials } from "./credentials";

type Editor = { kind: "create" } | { kind: "duplicate"; from: ApiClient } | { kind: "edit"; client: ApiClient };

const muted = (text: string) => h("span", { class: "hv-muted" }, text);
const plainList = (items: string[]) =>
  h(
    "ul",
    { class: "hv-plain-list" },
    items.map((item) => h("li", null, item)),
  );
const activeBadge = (client: ApiClient) => badge(client.active ? "active" : "disabled", client.active ? "success" : "neutral");

/** Whose app a client is, for the spaces HappyView holds. */
function consentBadge(required: boolean): HTMLElement {
  return h(
    "span",
    { class: "hv-inline" },
    badge(required ? "Needs consent" : "Own app", required ? "accent" : "neutral"),
    h(
      "span",
      { class: "hv-visually-hidden" },
      required
        ? ": users consent before it reaches the spaces HappyView holds for them."
        : ": your own app, reaching the spaces HappyView holds for its users without their separate consent.",
    ),
  );
}

/**
 * The apps registered to call this instance's XRPC endpoints
 * (GET /admin/api-clients), with register, edit, disable, and delete. A
 * confidential client's secret is shown once, in its own dialog. Disable
 * cuts every app off, so it asks first. HappyView's built-in client is
 * marked, listed last, and can't change.
 */
export function clientsPanel(panel: HTMLElement, root: HTMLElement, { api, basePath, viewerDid }: CoreInstance, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const within = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const searchSlot = within<HTMLElement>("[data-slot=search]");
  const search = within<HTMLInputElement>("[data-hv-search] input");
  const controlsSlot = within<HTMLElement>("[data-slot=controls]");
  const viewSlot = within<HTMLElement>("[data-slot=view]");
  const upgradeSlot = within<HTMLElement>("[data-slot=upgrade]");
  const register = within<HTMLButtonElement>("[data-action=register]");
  const filterPanel = within<HTMLElement>("#client-filters");
  const failureSlot = within<HTMLElement>("[data-slot=failure]");
  const slot = within<HTMLElement>("[data-slot=list]");
  const moreSlot = within<HTMLElement>("[data-slot=more]");
  const sheet = $<HTMLDialogElement>("#api-client-sheet");
  const editing = $<HTMLDialogElement>("#api-client-form");
  const registered = $<HTMLDialogElement>("#api-client-registered");
  const deleting = $<HTMLDialogElement>("#api-client-delete");
  const disabling = $<HTMLDialogElement>("#api-client-disable");
  const consenting = $<HTMLDialogElement>("#api-client-consent");
  const copy = $<HTMLTemplateElement>("template[data-copy]");
  const consentHelp = $<HTMLTemplateElement>("template[data-consent-help]");
  const input = (id: string) => $<HTMLInputElement>(`#${id}`);
  const tableShown = () => viewSlot.querySelector<HTMLElement>("[data-hv-view-toggle]")?.dataset.view === "table";
  const team = resource(
    () => api.listTeam(),
    () => draw(),
    signal,
  );
  const defaults = resource(
    () => api.getRateLimitDefaults(),
    () => drawDefaultLimit(),
    signal,
  );
  const sheets = credentials(root, api, signal);

  let query = "";
  let busy: string | null = null;
  let failure: unknown = null;
  let showingId: string | null = null;
  let sheetView: ClientView = "details";
  let editor: Editor | null = null;
  let form: ClientForm = { ...BLANK_CLIENT };
  let target: ApiClient | null = null;
  let consent = false;

  const controls = listing(
    panel,
    "client",
    { sort: "name", descending: false, filters: {} },
    (state) => {
      paging.ask(clientQuery(query, state));
      draw();
    },
    signal,
  );
  const paging = pagedList(
    (q) => api.pageApiClients(q),
    clientQuery("", controls.get()),
    () => draw(),
    signal,
    { basePath, key: "api-clients" },
  );

  search.addEventListener(
    "input",
    () => {
      query = search.value;
      paging.ask(clientQuery(query, controls.get()));
      draw();
    },
    { signal },
  );
  viewSlot.addEventListener("hv-view-change", () => draw(), { signal });

  const loaded = () => {
    const state = paging.get();
    return state.status === "ready" ? state.data : [];
  };
  const showing = () => loaded().find((c) => c.id === showingId) ?? null;
  const canEdit = () => {
    const viewer = resolveViewer(team.get(), viewerDid);
    return viewer.ready && viewer.holds("api-clients:edit");
  };

  const setActive = async (client: ApiClient, active: boolean) => {
    busy = client.id;
    failure = null;
    draw();
    try {
      await api.setApiClientActive(client.id, active);
      paging.reload();
    } catch (cause) {
      failure = cause ?? new Error("That didn't work. Try again.");
    } finally {
      busy = null;
      draw();
    }
  };

  /** A client's controls: Edit, and the rarer ones in a menu (HAP-460). None for the built-in client. */
  const actions = (client: ApiClient, where: string) => {
    if (client.builtin) return null;
    const may = viewing({ api, viewerDid });
    const edits = api.capabilities.patchRequests && may.holds("api-clients:edit");
    const edit =
      edits &&
      button(
        {
          "aria-label": `Edit ${client.name}`,
          "data-keep": `${where}-edit-${client.id}`,
          onclick: (event) => openEditor({ kind: "edit", client }, event.currentTarget as HTMLElement),
        },
        "Edit",
      );
    if (edit) loading(edit, busy === client.id);
    const items: ActionEntry[] = [
      ...(may.holds("api-clients:create") ? [{ label: "Duplicate", onSelect: () => openEditor({ kind: "duplicate", from: client }) }] : []),
      ...(api.capabilities.spaceConsent && edits && client.spaceConsent !== undefined
        ? [
            {
              label: "Space consent…",
              onSelect: () => {
                target = client;
                consent = Boolean(client.spaceConsent);
                consenting.querySelector(".hv-dialog-title")!.textContent = `Space consent for ${client.name}`;
                drawConsent();
                openDialog(consenting);
              },
            },
          ]
        : []),
      ...(edits
        ? [
            {
              label: client.active ? "Disable…" : "Enable",
              onSelect: () => {
                if (!client.active) return void setActive(client, true);
                target = client;
                disabling.querySelector(".hv-dialog-title")!.textContent = `Disable ${client.name}?`;
                openDialog(disabling);
              },
            },
          ]
        : []),
      ...(may.holds("api-clients:delete")
        ? [
            {
              label: "Delete…",
              tone: "danger" as const,
              onSelect: () => {
                target = client;
                deleting.querySelector(".hv-dialog-title")!.textContent = `Delete ${client.name}?`;
                openDialog(deleting);
              },
            },
          ]
        : []),
    ];
    return [
      edit,
      items.length > 0 &&
        actionMenu({
          id: `client-more-${where}-${client.id}`,
          label: `More actions for ${client.name}`,
          items,
          icon: { grid: 24, name: "more" },
          appearance: "icon",
        }),
    ];
  };

  const open = (client: ApiClient, event: Event) => {
    showingId = client.id;
    sheetView = "details";
    drawSheet();
    openDialog(sheet, event.currentTarget as HTMLElement);
  };
  const opener = (client: ApiClient, kind: "cell" | "row") =>
    h(
      "button",
      {
        type: "button",
        class: kind === "cell" ? "hv-cell-button" : "hv-row-button",
        "data-keep": `client-${kind}-${client.id}`,
        onclick: (event) => open(client, event),
      },
      client.name,
    );

  const table = (clients: ApiClient[]) =>
    h(
      "div",
      { class: "hv-table-wrap" },
      stackedTable(h(
        "table",
        { class: "hv-table" },
        h("caption", { class: "hv-visually-hidden" }, "API clients"),
        h(
          "thead",
          null,
          h(
            "tr",
            null,
            ["name", "status", "client key", "rate limit", "created"].map((column) => h("th", { scope: "col" }, column)),
          ),
        ),
        h(
          "tbody",
          null,
          clients.map((client) =>
            h(
              "tr",
              { "data-muted": client.active ? undefined : "true" },
              h("th", { scope: "row" }, opener(client, "cell")),
              h("td", null, h("span", { class: "hv-inline" }, client.builtin && badge("built in"), activeBadge(client))),
              h("td", { class: "hv-mono" }, client.key),
              h("td", null, rateLimitLine(client) ?? muted("instance default")),
              h("td", null, timestamp(client.createdAt)),
            ),
          ),
        ),
      )),
    );

  const cards = (clients: ApiClient[]) =>
    h(
      "ul",
      { class: "hv-rows", "data-wide": "grid", "aria-label": "API clients" },
      clients.map((client) => {
        const controls = actions(client, "row");
        return h(
          "li",
          null,
          h(
            "article",
            { class: "hv-row", "data-muted": client.active ? undefined : "true" },
            h(
              "div",
              { class: "hv-row-main" },
              h(
                "div",
                { class: "hv-row-head" },
                h("h2", { class: "hv-row-title" }, opener(client, "row")),
                h(
                  "span",
                  { class: "hv-inline" },
                  client.builtin && badge("built in"),
                  activeBadge(client),
                  api.capabilities.spaceConsent && client.spaceConsent !== undefined && consentBadge(client.spaceConsent),
                ),
              ),
              h(
                "dl",
                { class: "hv-facts" },
                fact(
                  "client key",
                  h("span", { class: "hv-inline hv-row-facts-layer" }, client.key, copyButton(copy, client.key, `Copy ${client.name}'s client key`)),
                ),
                fact("rate limit", rateLimitLine(client) ?? muted("instance default")),
                fact("created at", stacked(client.createdAt)),
              ),
              controls && h("div", { class: "hv-row-foot" }, controls),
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
    paging.ask(clientQuery("", controls.get()));
    draw();
  };

  function draw(): void {
    const state = paging.get();
    const clients = loaded();
    const empty = paging.empty();
    // Paged, only what the instance does is offered: a date would filter a page, not the list.
    const filters = paging.paged() ? CLIENT_FILTERS.filter((f) => f.kind === "choice") : CLIENT_FILTERS;
    for (const range of filterPanel.querySelectorAll<HTMLElement>("fieldset")) range.hidden = paging.paged();
    searchSlot.hidden = empty;
    controlsSlot.hidden = empty;
    register.hidden = state.status === "error";
    viewSlot.hidden = state.status !== "ready" || empty;
    const limit = api.knownPlanLimit("api_clients");
    redraw(
      upgradeSlot,
      state.status === "ready" && atCap(limit, clients.filter((c) => c.active && !c.builtin).length) && limit?.action && upgradeLink(limit.action),
    );
    failureSlot.hidden = !failure;
    failureSlot.replaceChildren(frag(failure ? errorWords(failure) : null));
    const shown = paging.paged()
      ? clients
      : applyList(
          clients.filter((c) => matchesClient(c, query)),
          controls.get(),
          CLIENT_SORTS,
          filters,
          (a, b) => Number(a.builtin) - Number(b.builtin) || a.name.localeCompare(b.name),
        );
    redraw(
      slot,
      state.status === "loading"
        ? skeleton("Loading API clients…")
        : (pending(state, "API clients", paging.reload) ??
            (empty
              ? emptyState("No API clients yet", h("p", null, "An app needs a client key to call this instance's endpoints."))
              : shown.length === 0
                ? h(
                    "div",
                    { class: "hv-state hv-state--empty" },
                    h("h2", { class: "hv-state-title" }, "No API clients match"),
                    h("div", { class: "hv-state-action" }, button({ onclick: clearAll }, "Clear filters")),
                  )
                : tableShown()
                  ? table(shown)
                  : cards(shown))),
    );
    redraw(moreSlot, loadMore(paging, "client-more"));
    if (sheet.open) drawSheet();
  }

  function details(client: ApiClient): HTMLElement {
    return h(
      "dl",
      { class: "hv-facts hv-facts--two" },
      fact(
        "status",
        h(
          "span",
          { class: "hv-inline" },
          client.builtin && badge("built in"),
          activeBadge(client),
          api.capabilities.spaceConsent && client.spaceConsent !== undefined && consentBadge(client.spaceConsent),
        ),
      ),
      fact("type", client.type ?? muted("not reported")),
      fact("client key", h("span", { class: "hv-inline" }, client.key, copyButton(copy, client.key, `Copy ${client.name}'s client key`)), true),
      fact("client metadata", client.clientIdUrl, true),
      fact("home", client.clientUri, true),
      client.redirectUris && fact("redirect uris", plainList(client.redirectUris), true),
      client.type === "public" &&
        client.allowedOrigins &&
        fact("allowed origins", client.allowedOrigins.length ? plainList(client.allowedOrigins) : muted("any origin"), true),
      fact("rate limit", rateLimitLine(client) ?? muted("instance default")),
      fact("scopes", client.scopes),
      client.ownerDid && fact("owner", identity(api, undefined, client.ownerDid), true),
      client.parentClientId &&
        fact("parent client", loaded().find((c) => c.id === client.parentClientId)?.name ?? h("span", { class: "hv-mono" }, client.parentClientId)),
      fact("created at", stacked(client.createdAt)),
    );
  }

  function drawSheet(): void {
    const client = showing();
    const views = client ? clientViews(client) : [];
    if (!views.includes(sheetView)) sheetView = "details";
    sheet.querySelector(".hv-dialog-title")!.textContent = client?.name ?? "API client";
    sheet.classList.toggle("hv-dialog--wide", views.length > 1);
    redraw(sheet.querySelector("[data-slot=actions]")!, client && actions(client, "sheet"));
    redraw(
      sheet.querySelector("[data-slot=views]")!,
      client &&
        views.length > 1 &&
        h(
          "div",
          { class: "hv-segmented", role: "group", "aria-label": `${client.name}'s sections` },
          views.map((v) =>
            h(
              "button",
              {
                type: "button",
                "aria-pressed": String(v === sheetView),
                "data-keep": `client-section-${v}`,
                onclick: () => {
                  sheetView = v;
                  drawSheet();
                },
              },
              CLIENT_VIEW_LABELS[v],
            ),
          ),
        ),
    );
    const body = sheet.querySelector<HTMLElement>("[data-slot=body]")!;
    if (!client || sheetView === "details") {
      sheets.stop();
      redraw(body, client && details(client));
      return;
    }
    sheets.show(client, sheetView, canEdit(), body);
  }
  sheet.addEventListener(
    "hv-dialog-close",
    () => {
      showingId = null;
      sheets.stop();
    },
    { signal },
  );

  const redirects = listField({
    label: "Redirect URIs",
    itemLabel: (i) => `Redirect URI ${i + 1}`,
    placeholder: "https://example.com/oauth/callback",
    onChange: (rows) => (form = { ...form, redirects: rows.join("\n") }),
  });
  const origins = listField({
    label: "Allowed origins",
    help: "Browser requests from other origins are refused. None allows any.",
    itemLabel: (i) => `Allowed origin ${i + 1}`,
    placeholder: "https://example.com",
    onChange: (rows) => (form = { ...form, origins: rows.join("\n") }),
  });
  editing.querySelector("[data-slot=redirects]")!.append(redirects.element);
  editing.querySelector("[data-slot=origins]")!.append(origins.element);
  editing.querySelector("[data-slot=consent-help]")!.append(consentHelp.content.cloneNode(true));
  const idUrlHelper = $<HTMLElement>("#client-id-url-helper");
  const confirmLabel = editing.querySelector("[data-confirm] .hv-button-body > span:last-child")!;

  function drawDefaultLimit(): void {
    const state = defaults.get();
    editing.querySelector("[data-slot=default-limit]")!.textContent =
      state.status === "ready" && state.data
        ? `Instance default (${formatCount(state.data.capacity)} tokens, ${state.data.refill} per second)`
        : "Instance default";
  }

  const editingClient = () => (editor?.kind === "edit" ? editor.client : null);
  const read = () => {
    const checked = (id: string) => input(id).checked;
    form = {
      ...form,
      name: input("client-name").value,
      clientIdUrl: input("client-id-url").value,
      clientUri: input("client-uri").value,
      scopes: input("client-scopes").value,
      capacity: input("client-capacity").value,
      refill: input("client-refill").value,
      type: checked("client-type-public") ? "public" : "confidential",
      rateMode: checked("client-rate-custom") ? "custom" : checked("client-rate-off") ? "off" : "default",
      spaceConsent: checked("client-owner-theirs") ? true : checked("client-owner-mine") ? false : null,
    };
  };
  const syncForm = () => {
    const client = editingClient();
    origins.element.hidden = !(client ? editsOrigins(client) : form.type === "public");
    editing.querySelector<HTMLElement>("[data-slot=bucket]")!.hidden = form.rateMode !== "custom";
  };
  editing.addEventListener(
    "input",
    () => {
      read();
      syncForm();
    },
    { signal },
  );

  function openEditor(next: Editor, from?: HTMLElement): void {
    editor = next;
    form = next.kind === "create" ? { ...BLANK_CLIENT } : formFrom(next.kind === "edit" ? next.client : next.from, next.kind === "edit" ? "edit" : "duplicate");
    const client = editingClient();
    editing.querySelector(".hv-dialog-title")!.textContent =
      next.kind === "edit" ? `Edit ${next.client.name}` : next.kind === "duplicate" ? `Register a copy of ${next.from.name}` : "Register a client";
    confirmLabel.textContent = client ? "Save" : "Register client";
    input("client-name").value = form.name;
    input("client-id-url").value = form.clientIdUrl;
    input("client-uri").value = form.clientUri;
    input("client-scopes").value = form.scopes;
    input("client-capacity").value = form.capacity;
    input("client-refill").value = form.refill;
    input("client-type-confidential").checked = form.type === "confidential";
    input("client-type-public").checked = form.type === "public";
    input("client-rate-default").checked = form.rateMode === "default";
    input("client-rate-custom").checked = form.rateMode === "custom";
    input("client-rate-off").checked = form.rateMode === "off";
    input("client-owner-mine").checked = form.spaceConsent === false;
    input("client-owner-theirs").checked = form.spaceConsent === true;
    for (const part of editing.querySelectorAll<HTMLElement>("[data-when=new]")) part.hidden = client !== null;
    idUrlHelper.hidden = next.kind !== "duplicate";
    if (next.kind === "duplicate") input("client-id-url").setAttribute("aria-describedby", idUrlHelper.id);
    else input("client-id-url").removeAttribute("aria-describedby");
    redirects.element.hidden = client !== null && client.redirectUris === undefined;
    redirects.set(redirectRows(form.redirects));
    origins.set(redirectRows(form.origins));
    editing.querySelector<HTMLElement>("[data-slot=rate-off]")!.hidden = !(api.capabilities.rateLimitOff || form.rateMode === "off");
    editing.querySelector<HTMLElement>("[data-slot=owner]")!.hidden = !(api.capabilities.spaceConsent && !client);
    drawDefaultLimit();
    syncForm();
    openDialog(editing, from);
  }

  register.addEventListener("click", () => openEditor({ kind: "create" }, register), { signal });
  confirming(
    editing,
    async () => {
      read();
      const client = editingClient();
      const problem = clientProblem(form, { editing: client ? { redirects: client.redirectUris !== undefined } : undefined, httpsOnly: policy().httpsOnly });
      if (problem) throw new Error(problem);
      const rateLimit = rateLimitOf(form) as RateLimit;
      if (client) {
        const patch: ApiClientPatch = {
          name: form.name.trim(),
          clientUri: form.clientUri.trim(),
          ...(client.redirectUris !== undefined ? { redirectUris: splitList(form.redirects) } : {}),
          ...(form.scopes.trim() ? { scopes: form.scopes.trim() } : {}),
          ...(editsOrigins(client) ? { allowedOrigins: splitList(form.origins) } : {}),
          // Only a changed limit is sent, so saving a name never rewrites it.
          ...(sameLimit(rateLimit, rateLimitOf(formFrom(client, "edit")) as RateLimit) ? {} : { rateLimit }),
        };
        await api.updateApiClient(client.id, patch);
        paging.reload();
        return;
      }
      if (api.capabilities.spaceConsent && form.spaceConsent === null) throw new Error("Choose whether this is your own app or someone else's.");
      const created = await api.createApiClient({
        name: form.name.trim(),
        type: form.type,
        clientIdUrl: form.clientIdUrl.trim(),
        clientUri: form.clientUri.trim(),
        redirectUris: splitList(form.redirects),
        ...(form.type === "public" ? { allowedOrigins: splitList(form.origins) } : {}),
        scopes: form.scopes.trim() || undefined,
        // Always sent where the release has it: the API's own default is false.
        ...(api.capabilities.spaceConsent ? { requireSpaceConsent: form.spaceConsent ?? false } : {}),
        rateLimit,
      });
      drawRegistered(created.client, created.secret);
      editing.addEventListener("hv-dialog-close", () => openDialog(registered), { once: true, signal });
      paging.reload();
    },
    {},
    signal,
  );
  editing.addEventListener(
    "hv-dialog-close",
    () => {
      editor = null;
      form = { ...BLANK_CLIENT };
    },
    { signal },
  );

  function drawRegistered(client: ApiClient, secret: string | null): void {
    registered.querySelector(".hv-dialog-title")!.textContent = `${client.name} is registered`;
    if (secret) registered.setAttribute("closedby", "none");
    else registered.removeAttribute("closedby");
    redraw(
      registered.querySelector("[data-slot=registered]")!,
      h(
        "div",
        { class: "hv-form" },
        h(
          "section",
          { class: "hv-section", "aria-labelledby": "registered-key" },
          h("h3", { id: "registered-key", class: "hv-section-title" }, "client key"),
          h("p", { class: "hv-secret" }, h("span", null, client.key), copyButton(copy, client.key, "Copy the client key")),
          h(
            "p",
            { class: "hv-sub" },
            "Send it as the ",
            h("code", null, "X-Client-Key"),
            " header or the ",
            h("code", null, "client_key"),
            " query parameter.",
          ),
        ),
        secret
          ? h(
              "section",
              { class: "hv-section", "aria-labelledby": "registered-secret" },
              h("h3", { id: "registered-secret", class: "hv-section-title" }, "client secret"),
              h("p", { class: "hv-secret" }, h("span", null, secret), copyButton(copy, secret, "Copy the secret")),
              h(
                "p",
                { class: "hv-sub" },
                "Copy it now. It won't be shown again. Send it as the ",
                h("code", null, "X-Client-Secret"),
                " header from your server; browser requests are checked by their Origin instead.",
              ),
            )
          : h(
              "p",
              { class: "hv-sub" },
              "A public client signs in with PKCE, not a secret. ",
              h(
                "a",
                { href: PKCE_DOCS, target: "_blank", rel: "noreferrer" },
                "How PKCE sign-in works",
                h("span", { class: "hv-visually-hidden" }, " (opens in a new tab)"),
              ),
            ),
      ),
    );
  }
  registered.addEventListener("hv-dialog-close", () => redraw(registered.querySelector("[data-slot=registered]")!, null), { signal });

  confirming(
    deleting,
    async () => {
      if (!target) return;
      await api.deleteApiClient(target.id);
      // Close its sheet first: it showed what's now gone, and its focus has to go back to the page.
      if (sheet.open) sheet.close();
      paging.reload();
    },
    { after: focusToolbar },
    signal,
  );
  confirming(
    disabling,
    async () => {
      if (!target) return;
      await api.setApiClientActive(target.id, false);
      paging.reload();
    },
    {},
    signal,
  );

  function drawConsent(): void {
    const turningOn = target !== null && !target.spaceConsent && consent;
    redraw(
      consenting.querySelector("[data-slot=switch]")!,
      switchRow({
        label: CONSENT_LABEL,
        description: consentHelp.content.cloneNode(true),
        checked: consent,
        keep: "client-consent",
        onChange: (on) => {
          consent = on;
          drawConsent();
        },
      }),
    );
    consenting.querySelector<HTMLElement>("[data-slot=warning]")!.hidden = !turningOn;
    if (turningOn) consenting.setAttribute("aria-describedby", "consent-warning");
    else consenting.removeAttribute("aria-describedby");
    const confirm = consenting.querySelector<HTMLButtonElement>("[data-confirm]")!;
    confirm.classList.toggle("hv-button--danger", turningOn);
    confirm.classList.toggle("hv-button--primary", !turningOn);
  }
  confirming(
    consenting,
    async () => {
      if (!target) return;
      if (consent !== Boolean(target.spaceConsent)) await api.setApiClientSpaceConsent(target.id, consent);
      paging.reload();
    },
    {},
    signal,
  );

  drawDefaultLimit();
  draw();
}
