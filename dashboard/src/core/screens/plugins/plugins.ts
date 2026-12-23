import { openDialog } from "@happyview/design-system/behaviors";
import { manifestUrlProblem } from "../../data/plugins";
import { confirming } from "../../dom/confirm";
import { redraw } from "../../dom/h";
import { host } from "../../dom/host";
import { choiceMenu } from "../../dom/menu";
import { resource } from "../../dom/resource";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { pluginQuery, sortOf, SORT_OPTIONS, type PluginParams, type PluginScope } from "./rules";
import { SearchAddress } from "./searchAddress";
import { pluginsView } from "./view";

/** Set when the scope switch moves to the other set's page, so focus lands back on the switch there. */
let switching = false;

onInstance("[data-screen=plugins]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const route = resolveCoreRoute(relativePath(instance));
  root.hidden = route.screen !== "plugins" && route.screen !== "plugin-catalogue";
  if (root.hidden) return;
  const scope: PluginScope = route.screen === "plugins" ? "installed" : "registry";
  const segmented = $<HTMLElement>("[data-hv-segmented]");
  const search = $<HTMLInputElement>("#plugins-search");
  const searchLabel = $<HTMLLabelElement>("label[for=plugins-search]");
  const status = $<HTMLElement>("[data-slot=status]");
  const typeField = $<HTMLElement>("[data-slot=type-field]");
  const sortField = $<HTMLElement>("[data-slot=sort-field]");
  const body = $<HTMLElement>("[data-slot=body]");
  const fromUrl = $<HTMLDialogElement>("#plugins-from-url");
  const manifest = $<HTMLInputElement>("#plugins-manifest");

  const params = () => new URLSearchParams(window.location.search);
  let query = params().get("q") ?? "";
  const pageOf = (target: PluginScope) => `${basePath}${target === "installed" ? corePaths.plugins() : corePaths.pluginCatalogue()}`;
  const at = (target: PluginScope, changes: PluginParams = {}) => pageOf(target) + pluginQuery(params(), { q: query, ...changes });

  // The address follows the search once typing pauses (Safari throttles replaceState); leaving the page drops a pending write.
  const write = (to: string) => window.history.replaceState(window.history.state, "", to);
  const address = new SearchAddress(at(scope));
  signal.addEventListener("abort", () => address.stop(), { once: true });

  const installed = resource(() => api.listPlugins(), draw, signal, { basePath, key: "plugins" });
  const catalogue = resource(() => api.listPluginCatalogue(), draw, signal, { basePath, key: "plugin-catalogue" });

  for (const segment of segmented.querySelectorAll("button")) segment.setAttribute("aria-pressed", String(segment.value === scope));
  searchLabel.textContent = scope === "installed" ? "Search installed plugins" : "Search the registry";
  search.value = query;
  search.dispatchEvent(new Event("input", { bubbles: true }));
  sortField.hidden = scope !== "installed";
  if (switching) {
    switching = false;
    segmented.querySelector<HTMLElement>("[aria-pressed=true]")?.focus();
  }

  const change = (changes: PluginParams) => {
    if (changes.q !== undefined) {
      query = changes.q;
      search.value = query;
      search.dispatchEvent(new Event("input", { bubbles: true }));
    }
    const to = at(scope, changes);
    address.go(to);
    write(to);
    draw();
  };

  segmented.addEventListener(
    "hv-segment-change",
    (event) => {
      const next = event.detail.value as PluginScope;
      if (next === scope) return;
      const to = at(next);
      address.go(to);
      switching = true;
      host().navigate(to);
    },
    { signal },
  );

  search.addEventListener(
    "input",
    () => {
      if (search.value === query) return;
      query = search.value;
      address.want(at(scope), write);
      draw();
    },
    { signal },
  );

  $<HTMLButtonElement>("[data-action=from-url]").addEventListener("click", (event) => openDialog(fromUrl, event.currentTarget as HTMLElement), { signal });
  fromUrl.addEventListener("close", () => (manifest.value = ""), { signal });
  confirming(
    fromUrl,
    async () => {
      const problem = manifestUrlProblem(manifest.value);
      if (problem) throw new Error(problem);
      host().navigate(`${basePath}${corePaths.pluginInstallUrl(manifest.value.trim())}`);
    },
    { enter: true },
    signal,
  );

  // The count is said once typing pauses, not at every key.
  let spoken: ReturnType<typeof setTimeout> | undefined;
  signal.addEventListener("abort", () => clearTimeout(spoken), { once: true });

  function draw(): void {
    if (signal.aborted) return;
    const current = params();
    const type = current.get("type") ?? "";
    const sort = sortOf(current.get("sort"));
    const loaded = installed.get();
    $<HTMLElement>("[data-slot=no-key]").hidden = !(loaded.status === "ready" && !loaded.data.encryptionConfigured);
    const view = pluginsView({
      scope,
      installed: loaded,
      catalogue: catalogue.get(),
      query,
      type,
      sort,
      basePath,
      at,
      onChange: change,
      onInstallFromUrl: () => openDialog(fromUrl, document.activeElement),
      retry: { installed: installed.reload, registry: catalogue.reload },
    });
    for (const segment of segmented.querySelectorAll("button")) segment.textContent = view.scopes[segment.value as PluginScope];
    clearTimeout(spoken);
    spoken = setTimeout(() => (status.textContent = view.status), 300);
    typeField.hidden = view.types.length <= 2;
    redraw(
      $("[data-slot=type]"),
      !typeField.hidden && choiceMenu({ id: "plugins-type", labelledby: "plugins-type-label", value: type, options: view.types, onSelect: (next) => change({ type: next }) }),
    );
    redraw(
      $("[data-slot=sort]"),
      scope === "installed" && choiceMenu({ id: "plugins-sort", labelledby: "plugins-sort-label", value: sort, options: SORT_OPTIONS, onSelect: (next) => change({ sort: next === "attention" ? "" : next }) }),
    );
    redraw(body, view.body);
  }
  draw();
});
