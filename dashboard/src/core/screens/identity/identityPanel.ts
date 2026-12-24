import { openDialog } from "@happyview/design-system/behaviors";
import type { ServiceEntry, ServiceIdentity, VerificationMethod } from "../../data/types";
import { badge, cloneFrom, settingRow, stackedTable } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { fieldMessage } from "../../dom/controls";
import { button, h, redraw, skeleton, type Child } from "../../dom/h";
import { failed, resource, staleNotice, type Loaded, type Resource } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { toast } from "../../ui/toasts";
import { viewing } from "../../shell/viewer";
import { accessSheet } from "./accessSheet";
import { didWebSheet } from "./didWebSheet";
import { modeSheet } from "./modeSheet";
import { canSyncPlc, fragmentProblem, IDENTITY_MODES, keyName, keyNameProblem, markServicesChanged, servicesNeedSync } from "./rules";
import { DEFAULT_SERVICE, RESERVED_METHODS } from "./serviceEntry";
import { setupSection } from "./setupSection";
import { syncSheet } from "./syncSheet";

const template = (root: HTMLElement, name: string) => root.querySelector<HTMLTemplateElement>(`template[data-icon=${name}]`)!;

/** Core's ResourceView: its loading rows, its failure, or what `ready` draws under a stale notice. */
function view<T>(loaded: Loaded<T>, what: string, label: string, rows: number, retry: () => void, ready: (data: T) => Child): Child {
  if (loaded.status === "loading") return skeleton(label, rows);
  if (loaded.status === "error") return failed(what, loaded, retry);
  return [staleNotice(loaded, retry), ready(loaded.data)];
}

/**
 * Service Identity's Identity tab: how the instance identifies itself, the
 * services in its DID document and its verification methods. The writes
 * are offered only to settings:manage, which HappyView asks for on every
 * one of them (review, Dec 2).
 */
export function identityPanel(panel: HTMLElement, root: HTMLElement, instance: CoreInstance, signal: AbortSignal): void {
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const icons = {
    plus: template(root, "plus"),
    check: template(root, "check"),
    alert: template(root, "alert"),
    close: template(root, "close"),
  };
  const sliders = template(root, "sliders");
  const trash = template(root, "trash");
  const identityState = panel.querySelector<HTMLElement>("[data-slot=identity-state]")!;
  const identitySection = panel.querySelector<HTMLElement>("[data-slot=identity-section]")!;
  const identitySlot = panel.querySelector<HTMLElement>("[data-slot=identity]")!;
  const servicesSlot = panel.querySelector<HTMLElement>("[data-slot=services]")!;
  const servicesSearch = panel.querySelector<HTMLElement>("[data-slot=services-search]")!;
  const serviceSearch = servicesSearch.querySelector<HTMLInputElement>("input")!;
  let serviceQuery = "";
  const chosen = new Set<string>();
  const methodsSlot = panel.querySelector<HTMLElement>("[data-slot=methods]")!;
  const changeMode = panel.querySelector<HTMLButtonElement>("[data-action=change-mode]")!;
  const syncButton = panel.querySelector<HTMLButtonElement>("[data-action=sync]")!;
  const addService = panel.querySelector<HTMLButtonElement>("[data-action=add-service]")!;
  const addKey = panel.querySelector<HTMLButtonElement>("[data-action=add-key]")!;

  const identity = resource(() => api.getServiceIdentity(), draw, signal, {
    basePath,
    key: "service-identity",
  });
  const services = resource(() => api.listServiceEntries(), draw, signal, {
    basePath,
    key: "service-entries",
  });
  const methods = resource(() => api.listVerificationMethods(), draw, signal, {
    basePath,
    key: "verification-methods",
  });
  // hv#623: a did:web's domain, shown and changed here; a did:web from before is asked to choose one.
  let webStatus: Resource<Awaited<ReturnType<typeof api.identitySetup.status>>> | null = null;
  let webStatusFor: string | null = null;

  const ready = <T>(r: Resource<T>) => {
    const loaded = r.get();
    return loaded.status === "ready" ? loaded.data : undefined;
  };
  const canManage = () => viewing(instance).holds("settings:manage");

  const openMode = modeSheet(root, instance, () => identity.reload(), signal);
  const openDomain = didWebSheet(
    root,
    instance,
    () => {
      identity.reload();
      webStatus?.reload();
    },
    signal,
  );
  const openSync = syncSheet(root, instance, draw, signal);
  const openAccess = accessSheet(root, instance, () => services.reload(), signal);

  // The Add service sheet, filled with the AppView service: from setup and from an empty list (Trezy, Dec 3 round 4).
  const adding = $<HTMLDialogElement>("#si-add-service");
  const fragment = $<HTMLInputElement>("#si-fragment");
  const type = $<HTMLInputElement>("#si-type");
  const askAddService = (filled = false) => {
    fragment.value = filled ? DEFAULT_SERVICE.fragment : "";
    type.value = filled ? DEFAULT_SERVICE.type : "";
    fragmentField();
    openDialog(adding);
  };
  const addAppViewService = () => askAddService(true);
  const fragmentField = () =>
    fieldMessage(fragment.closest(".hv-field")!, {
      error: fragmentProblem(fragment.value),
      helper: "Use the fragment your app's client sends in atproto-proxy.",
    });
  fragment.addEventListener("input", fragmentField, { signal });
  adding.addEventListener("hv-dialog-close", fragmentField, { signal });
  confirming(
    adding,
    async () => {
      const typed = fragment.value.trim();
      await api.createServiceEntry({
        fragment: fragment.value,
        type: type.value,
      });
      markServicesChanged(basePath);
      services.reload();
      toast(`Added ${typed.startsWith("#") ? typed : `#${typed}`}.`);
    },
    {
      ready: () => Boolean(fragment.value.trim() && type.value.trim() && !fragmentProblem(fragment.value)),
      enter: true,
    },
    signal,
  );
  addService.addEventListener("click", () => askAddService(), { signal });

  const addingKey = $<HTMLDialogElement>("#si-add-key");
  const keyInput = $<HTMLInputElement>("#si-key-name");
  const taken = () => (ready(methods) ?? []).map((m) => m.fragment.replace(/^#/, ""));
  const keyField = () =>
    fieldMessage(keyInput.closest(".hv-field")!, {
      error: keyNameProblem(keyName(keyInput.value), taken()),
      helper: "The instance makes a P-256 key and keeps its private half.",
    });
  keyInput.addEventListener("input", keyField, { signal });
  addingKey.addEventListener("hv-dialog-close", keyField, { signal });
  confirming(
    addingKey,
    async () => {
      const name = keyName(keyInput.value);
      await api.createVerificationMethod(name);
      markServicesChanged(basePath);
      methods.reload();
      toast(`Added #${name}.`);
    },
    {
      ready: () => Boolean(keyName(keyInput.value) && !keyNameProblem(keyName(keyInput.value), taken())),
      enter: true,
    },
    signal,
  );
  addKey.addEventListener("click", () => openDialog(addingKey), { signal });

  const removingKey = $<HTMLDialogElement>("#si-remove-key");
  let keyFor: VerificationMethod | null = null;
  confirming(
    removingKey,
    async () => {
      if (!keyFor) return;
      await api.deleteVerificationMethod(keyFor.fragment);
      markServicesChanged(basePath);
      methods.reload();
      toast(`Removed ${keyFor.fragment}.`);
    },
    {},
    signal,
  );

  const removingService = $<HTMLDialogElement>("#si-remove-service");
  const removingServices = $<HTMLDialogElement>("#si-remove-services");
  let serviceFor: ServiceEntry | null = null;
  serviceSearch.addEventListener(
    "input",
    () => {
      serviceQuery = serviceSearch.value;
      draw();
    },
    { signal },
  );
  confirming(
    removingServices,
    async () => {
      const ids = [...chosen];
      const results = await Promise.allSettled(ids.map((id) => api.deleteServiceEntry(id)));
      const gone = ids.filter((_, i) => results[i]!.status === "fulfilled");
      for (const id of gone) chosen.delete(id);
      if (gone.length) markServicesChanged(basePath);
      services.reload();
      const refused = results.find((r): r is PromiseRejectedResult => r.status === "rejected");
      if (refused) throw new Error(`Removed ${gone.length} of ${ids.length}. ${refused.reason instanceof Error ? refused.reason.message : "The rest weren't removed."}`);
      toast(`Removed ${gone.length} ${gone.length === 1 ? "service" : "services"}.`);
    },
    {},
    signal,
  );
  confirming(
    removingService,
    async () => {
      if (!serviceFor) return;
      await api.deleteServiceEntry(serviceFor.id);
      markServicesChanged(basePath);
      services.reload();
    },
    {},
    signal,
  );

  const facts = () => {
    const current = ready(identity);
    const manage = canManage();
    const plcMode = current?.mode === "did_plc";
    const canSync = canSyncPlc(api.capabilities.identityModes, manage, current);
    return { current, manage, plcMode, canSync };
  };

  const askRemoveKey = (method: VerificationMethod) => {
    keyFor = method;
    const { plcMode, canSync } = facts();
    removingKey.querySelector(".hv-dialog-title")!.textContent = `Remove ${method.fragment}?`;
    removingKey.querySelector("[data-slot=text]")!.textContent =
      `Anything signed with it can no longer be checked against the DID document, and the instance deletes the private key.${
        plcMode || canSync ? " The DID document keeps it until it's next synced to the PLC directory." : ""
      }`;
    openDialog(removingKey);
  };
  const askRemoveServices = () => {
    const one = chosen.size === 1;
    removingServices.querySelector(".hv-dialog-title")!.textContent = `Remove ${chosen.size} ${one ? "service" : "services"}?`;
    removingServices.querySelector("[data-confirm] .hv-button-body")!.textContent = one ? "Remove service" : "Remove services";
    removingServices.querySelector("[data-slot=text]")!.textContent = facts().plcMode
      ? `HappyView stops routing ${one ? "its lexicons through it" : "their lexicons through them"}. The DID document keeps ${one ? "it" : "them"} until the service entries are next synced to the PLC directory.`
      : one
        ? "It leaves the DID document, and the lexicons it served stop being routed through it."
        : "They leave the DID document, and the lexicons they served stop being routed through them.";
    openDialog(removingServices);
  };
  const askRemoveService = (entry: ServiceEntry) => {
    serviceFor = entry;
    removingService.querySelector(".hv-dialog-title")!.textContent = `Remove ${entry.fragment}?`;
    removingService.querySelector("[data-slot=text]")!.textContent = facts().plcMode
      ? "HappyView stops routing its lexicons through it. The DID document keeps it until the service entries are next synced to the PLC directory."
      : "It leaves the DID document, and the lexicons it served stop being routed through it.";
    openDialog(removingService);
  };

  const iconButton = (icon: HTMLTemplateElement, label: string, tooltip: string, keep: string, onclick: () => void, variant = "secondary") =>
    h(
      "button",
      {
        type: "button",
        class: `hv-icon-button hv-icon-button--${variant}`,
        "aria-label": label,
        "data-tooltip": tooltip,
        "data-keep": keep,
        onclick,
      },
      cloneFrom(icon),
    );
  const withPlus = (press: HTMLButtonElement) => {
    press.querySelector(".hv-button-body")!.prepend(cloneFrom(icons.plus));
    return press;
  };

  const setup = setupSection(
    panel.querySelector<HTMLElement>("[data-slot=setup]")!,
    {
      ...instance,
      root,
      icons,
      addService: addAppViewService,
      done: () => identity.reload(),
      changed: () => (identity.reload(), services.reload()),
    },
    signal,
  );

  function draw() {
    const { current, manage, canSync } = facts();
    const identityModes = api.capabilities.identityModes;
    // Trezy (Dec 3): the mode changes here, as HappyView's setup does it, where the instance allows it.
    changeMode.hidden = !(identityModes && manage);
    const webIdentity = current?.mode === "did_web" ? current : null;
    const asksStatus = identityModes && manage && webIdentity !== null;
    const statusKey = asksStatus ? (webIdentity.did ?? "") : null;
    if (statusKey !== webStatusFor) {
      webStatusFor = statusKey;
      webStatus = statusKey === null ? null : resource(() => api.identitySetup.status(), draw, signal);
    }
    // Only where the instance's status carries `did_web` (hv#623), whatever its version says (MARVIN, Dec 3).
    const webChoice = webStatus ? ready(webStatus)?.didWeb : undefined;
    const choosesDomain = asksStatus && webChoice !== undefined;
    const chosenDomain = webChoice ? webChoice.chosen : undefined;

    const loadedIdentity = identity.get();
    identitySection.hidden = loadedIdentity.status !== "ready";
    redraw(
      identityState,
      view(loadedIdentity, "the service identity", "Loading the identity…", 2, identity.reload, () => null),
    );
    redraw(
      identitySlot,
      loadedIdentity.status === "ready" &&
        ((id: ServiceIdentity | null) =>
          !id
            ? h("p", { class: "hv-muted" }, "Not set up.")
            : [
                settingRow("Mode", [id.mode], IDENTITY_MODES[id.mode] ? [IDENTITY_MODES[id.mode]!] : undefined),
                settingRow("DID", [id.did ?? h("span", { class: "hv-muted" }, "none")]),
                id.attachedAccountDid && settingRow("Attached account", [id.attachedAccountDid]),
                choosesDomain &&
                  chosenDomain &&
                  h(
                    "div",
                    { class: "hv-setting" },
                    h("span", { class: "hv-setting-label hv-mono" }, "Domain"),
                    h(
                      "span",
                      { class: "hv-setting-value hv-inline" },
                      h("span", null, chosenDomain),
                      button(
                        {
                          size: "sm",
                          "data-keep": "change-domain",
                          onclick: () => openDomain(id),
                        },
                        "Change domain",
                      ),
                    ),
                  ),
                choosesDomain &&
                  chosenDomain === null &&
                  id.setupComplete &&
                  h(
                    "div",
                    { class: "hv-notice hv-stack", role: "note" },
                    h(
                      "p",
                      null,
                      "This did:web follows whichever of the instance's domains a request comes in on. Choose the one it uses, so it doesn't change with how apps reach the instance.",
                    ),
                    h(
                      "div",
                      { class: "hv-section-actions" },
                      button(
                        {
                          variant: "primary",
                          "data-keep": "choose-domain",
                          onclick: () => openDomain(id),
                        },
                        "Choose its domain",
                      ),
                    ),
                  ),
                settingRow("Setup", [id.setupComplete ? badge("complete", "success") : badge("not finished", "warning")]),
              ])(loadedIdentity.data),
    );

    setupFor(current, manage);

    const entries = ready(services);
    if (entries) for (const id of [...chosen]) if (!entries.some((e) => e.id === id)) chosen.delete(id);
    servicesSearch.hidden = !entries?.length;
    syncButton.hidden = !canSync;
    const needsSync = canSync && servicesNeedSync(basePath);
    syncButton.toggleAttribute("data-active", needsSync);
    syncButton.querySelector(".hv-button-body")!.textContent = needsSync ? "Sync to PLC (changes waiting)" : "Sync to PLC";
    addService.hidden = !(entries && manage);
    // While setup offers its own first-entry step, that's the one form (review, Dec 3).
    const setupOffersEntry = identityModes && manage;
    redraw(
      servicesSlot,
      view(services.get(), "services", "Loading services…", 2, services.reload, (list: ServiceEntry[]) =>
        list.length === 0
          ? // MARVIN (Dec 3): with no service, apps can't reach the instance through its DID document; say so, and offer the usual one.
            current &&
            current.mode !== "not_exposed" &&
            !(setupOffersEntry && !current.setupComplete && (current.mode === "did_web" || current.mode === "did_plc"))
            ? h(
                "div",
                { class: "hv-notice hv-stack", role: "note" },
                h("p", null, "Add a service entry so apps can reach this instance through its DID document."),
                manage &&
                  h(
                    "div",
                    { class: "hv-section-actions" },
                    withPlus(
                      button(
                        {
                          variant: "primary",
                          "data-keep": "add-appview",
                          onclick: addAppViewService,
                        },
                        "Add AppView service",
                      ),
                    ),
                  ),
              )
            : h("p", { class: "hv-editor-readonly" }, "No services in the DID document.")
          : serviceTable(list, manage),
      ),
    );

    addKey.hidden = !(ready(methods) && manage);
    drawMethods(manage);
  }

  function serviceTable(all: ServiceEntry[], manage: boolean) {
    const q = serviceQuery.trim().toLowerCase();
    const list = q ? all.filter((e) => e.fragment.toLowerCase().includes(q) || e.type.toLowerCase().includes(q)) : all;
    const every = list.length > 0 && list.every((e) => chosen.has(e.id));
    const pick = (ids: string[], on: boolean) => {
      for (const id of ids) on ? chosen.add(id) : chosen.delete(id);
      draw();
    };
    return [
      manage &&
        chosen.size > 0 &&
        h(
          "div",
          { class: "hv-selection-bar", role: "region", "aria-label": "Selected services" },
          h("span", null, `${chosen.size} selected`),
          button({ variant: "danger", size: "sm", "data-keep": "remove-chosen", onclick: askRemoveServices }, "Remove selected"),
          button({ variant: "ghost", size: "sm", "data-keep": "clear-chosen", onclick: () => pick([...chosen], false) }, "Clear"),
        ),
      list.length === 0
        ? h("p", { class: "hv-editor-readonly" }, "No services match.")
        : h(
              "div",
              { class: "hv-table-wrap" },
              stackedTable(h(
                "table",
                { class: "hv-table" },
                h(
                  "thead",
                  null,
                  h(
                    "tr",
                    null,
                    manage &&
                      h(
                        "th",
                        { scope: "col", class: "hv-check-cell" },
                        Object.assign(
                          h("input", {
                            type: "checkbox",
                            "aria-label": "Select every service shown",
                            "data-keep": "choose-all",
                            checked: every,
                            onchange: () => pick(list.map((e) => e.id), !every),
                          }),
                          { indeterminate: !every && list.some((e) => chosen.has(e.id)) },
                        ),
                      ),
                    h("th", { scope: "col" }, "fragment id"),
                    h("th", { scope: "col" }, "type"),
                    h("th", { scope: "col" }, "xrpc access"),
                    h("th", { scope: "col" }, h("span", { class: "hv-visually-hidden" }, "actions")),
                  ),
                ),
                h(
                  "tbody",
                  null,
                  list.map((entry) =>
                    h(
                      "tr",
                      null,
                      manage &&
                        h(
                          "td",
                          { class: "hv-check-cell" },
                          h("input", {
                            type: "checkbox",
                            "aria-label": `Select ${entry.fragment}`,
                            "data-keep": `choose ${entry.id}`,
                            checked: chosen.has(entry.id),
                            onchange: () => pick([entry.id], !chosen.has(entry.id)),
                          }),
                        ),
                      h("th", { scope: "row", class: "hv-mono" }, entry.fragment),
                      h("td", null, entry.type),
                      h("td", null, badge(entry.access === "all" ? "All" : entry.access === "specific" ? "Specific" : "Unknown")),
                      h(
                        "td",
                        { class: "hv-actions-cell" },
                        manage &&
                          h(
                            "span",
                            { class: "hv-inline" },
                            iconButton(sliders, `XRPC access for ${entry.fragment}`, "XRPC access", `access ${entry.id}`, () => openAccess(entry)),
                            iconButton(
                              trash,
                              `Remove ${entry.fragment}`,
                              `Remove ${entry.fragment}`,
                              `remove ${entry.id}`,
                              () => askRemoveService(entry),
                              "danger",
                            ),
                          ),
                      ),
                    ),
                  ),
                ),
              )),
            ),
    ];
  }

  function drawMethods(manage: boolean) {
    redraw(
      methodsSlot,
      view(methods.get(), "verification methods", "Loading keys…", 1, methods.reload, (list: VerificationMethod[]) =>
        list.length === 0
          ? h("p", { class: "hv-editor-readonly" }, "No verification methods.")
          : list.map((method) =>
              h(
                "div",
                { class: "hv-setting hv-setting--top" },
                h("span", { class: "hv-setting-label hv-mono" }, method.fragment),
                h("span", { class: "hv-setting-value" }, h("span", null, method.keyType), h("span", { class: "hv-sub hv-break" }, method.publicKey)),
                // Spaces keeps #atproto_space itself (spaces-fix, Dec 3).
                manage &&
                  !RESERVED_METHODS.includes(method.fragment.replace(/^#/, "")) &&
                  iconButton(trash, `Remove ${method.fragment}`, "Remove", `remove-key ${method.id}`, () => askRemoveKey(method)),
              ),
            ),
      ),
    );
  }

  function setupFor(current: ServiceIdentity | null | undefined, manage: boolean) {
    const shown = current && api.capabilities.identityModes && manage ? current : null;
    setup(shown, ready(services)?.length);
  }

  changeMode.addEventListener("click", () => openMode(ready(identity) ?? null), { signal });
  syncButton.addEventListener(
    "click",
    () => {
      const current = ready(identity);
      if (current) openSync(current);
    },
    { signal },
  );
  draw();
}
