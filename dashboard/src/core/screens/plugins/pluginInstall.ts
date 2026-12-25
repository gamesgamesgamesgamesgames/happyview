import { openDialog } from "@happyview/design-system/behaviors";
import type { CataloguePlugin, PluginPreview } from "../../data/plugins";
import { badge } from "../../dom/bits";
import { button, emptyState, fact, h, loading, redraw, skeleton } from "../../dom/h";
import { failed, resource, viewState, type Resource } from "../../dom/resource";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { installPreview, pluginHeader } from "./installPreview";
import { capabilityList, publisherIdentity, releases, thirdPartyWarning } from "./parts";
import { defaultChannel, requestedVersion } from "./rules";

/**
 * Installing a plugin: a registry project the catalogue lists (on a
 * channel), or a manifest URL. Nothing is fetched until it's safe to: a
 * registry project is previewed only when the catalogue lists it (a link
 * naming any other DID and name is refused), and a URL only after an
 * explicit Preview that shows it in full.
 */
onInstance("[data-screen=plugin-install]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const route = resolveCoreRoute(relativePath(instance));
  root.hidden = route.screen !== "plugin-install" && route.screen !== "plugin-install-url";
  if (root.hidden) return;
  const copy = $<HTMLTemplateElement>("template[data-copy]");
  const confirm = $<HTMLDialogElement>("#plugin-third-party");
  const registryPart = $<HTMLElement>("[data-part=registry]");
  const urlPart = $<HTMLElement>("[data-part=url]");
  registryPart.hidden = route.screen !== "plugin-install";
  urlPart.hidden = route.screen !== "plugin-install-url";

  if (route.screen === "plugin-install-url") {
    const { manifest } = route;
    const ask = $<HTMLElement>("[data-part=url] [data-slot=ask]");
    $<HTMLElement>("[data-slot=manifest]").textContent = manifest;
    ask.hidden = false;
    $<HTMLButtonElement>("[data-action=preview]").addEventListener(
      "click",
      () => {
        ask.hidden = true;
        installPreview($("[data-part=url] [data-slot=preview]"), { api, basePath, manifest, copy, confirm }, signal);
      },
      { signal, once: true },
    );
    return;
  }
  if (route.screen !== "plugin-install") return;
  const { did, name } = route;
  const state = $<HTMLElement>("[data-slot=state]");
  const sheet = $<HTMLDialogElement>("#plugin-install-sheet");
  const panels = (tab: string) => $<HTMLElement>(`[data-panel=${tab}]`);
  const catalogue = resource(() => api.listPluginCatalogue(), draw, signal, { basePath, key: "plugin-catalogue" });
  const plugins = resource(() => api.listPlugins(), draw, signal, { basePath, key: "plugins" });
  let permissions: Resource<PluginPreview> | null = null;
  let installing: AbortController | null = null;
  signal.addEventListener("abort", () => installing?.abort(), { once: true });

  const project = (): CataloguePlugin | undefined => {
    const read = catalogue.get();
    return read.status === "ready" ? read.data.find((p) => p.publisherDid === did && p.id === name) : undefined;
  };

  // An Install on a version card opens the sheet with that version chosen.
  const install = (found: CataloguePlugin, version: string | undefined, opener: Element | null) => {
    installing?.abort();
    installing = new AbortController();
    sheet.querySelector<HTMLElement>(".hv-dialog-title")!.textContent = `Install ${found.name}`;
    installPreview(
      sheet.querySelector<HTMLElement>("[data-slot=preview]")!,
      { api, basePath, project: found, version, copy, foot: sheet.querySelector<HTMLElement>("[data-slot=foot]")!, confirm, sheet: true },
      AbortSignal.any([signal, installing.signal]),
    );
    openDialog(sheet, opener);
  };
  sheet.addEventListener("close", () => installing?.abort(), { signal });

  root.addEventListener(
    "hv-tab-change",
    (event) => {
      if (event.detail.tab.id === "registry-tab-permissions") drawPermissions();
    },
    { signal },
  );

  function drawPermissions(): void {
    const found = project();
    if (!found) return;
    permissions ??= resource(() => api.previewPlugin({ registry: { did, name, channel: defaultChannel(found) } }), drawPermissions, signal);
    const read = permissions.get();
    redraw(panels("permissions"), read.status === "loading" ? skeleton("Reading the plugin…", 3) : read.status === "error" ? failed("this plugin's permissions", read, permissions.reload) : capabilityList(read.data.capabilities));
  }

  function draw(): void {
    const read = catalogue.get();
    const waiting = read.status === "loading" ? skeleton("Reading the registry…", 4) : viewState(read, "the registry", catalogue.reload);
    const found = project();
    if (waiting || !found) {
      registryPart.hidden = true;
      redraw(
        state,
        waiting ??
          h(
            "div",
            { class: "hv-page" },
            emptyState(
              "The registry doesn't list that plugin",
              h("p", null, "Only plugins in the plugin registry install from here. ", h("span", { class: "hv-mono hv-break" }, did), " doesn't publish ", h("span", { class: "hv-mono" }, name), " there."),
            ),
          ),
      );
      return;
    }
    redraw(state, null);
    registryPart.hidden = false;
    const list = plugins.get();
    const installed = list.status === "ready" ? list.data.plugins.find((p) => p.id === name && p.registry?.did === did) : undefined;
    const listLoading = list.status === "loading";
    // An install link can name a version; the preview still shows it in full before anything installs.
    const asked = requestedVersion(window.location.search, found);
    const chosen = asked && "version" in asked ? asked.version : undefined;
    const press = button(
      { variant: "primary", "data-needs": "plugins:create", onclick: (event: Event) => !listLoading && install(found, chosen, event.currentTarget as Element) },
      chosen ? `Install ${chosen}` : "Install",
    );
    loading(press, listLoading);
    redraw(
      $("[data-slot=header]"),
      pluginHeader({
        title: found.name,
        subtitle: found.id,
        copy,
        meta: installed && badge(`installed ${installed.version}`, "success"),
        actions: installed
          ? h("a", { class: "hv-button hv-button--primary", href: `${basePath}${corePaths.plugin(installed.id)}` }, h("span", { class: "hv-button-body" }, "Open"))
          : press,
      }),
    );
    redraw($("[data-slot=warning]"), [
      !found.official && thirdPartyWarning(),
      asked &&
        "unknown" in asked &&
        h("p", { class: "hv-notice", role: "note" }, "The registry doesn't list ", h("span", { class: "hv-mono" }, asked.unknown), ` as an installable version of ${found.name}. Install offers the ${defaultChannel(found)} version.`),
    ]);
    const channels = Object.entries(found.channels);
    const about = (key: string, title: string, text: string | null | undefined) =>
      text && h("section", { class: "hv-section", "aria-labelledby": `plugin-${key}` }, h("h2", { id: `plugin-${key}`, class: "hv-section-title" }, title), h("p", { class: "hv-prose" }, text));
    redraw(
      panels("overview"),
      h(
        "div",
        { class: "hv-stack" },
        h(
          "dl",
          { class: "hv-facts" },
          fact("Publisher", publisherIdentity(api, did, found.official, signal), true),
          fact("Latest version", found.latestVersion ?? "none"),
          fact("Type", found.type),
          fact(
            "Channels",
            channels.length > 0
              ? h(
                  "span",
                  { class: "hv-stack-tight" },
                  channels.map(([key, c]) => h("span", null, `${key}: `, h("span", { class: "hv-mono" }, c.version), !c.installable && h("span", { class: "hv-sub" }, " (can't be installed)"))),
                )
              : h("span", { class: "hv-muted" }, "none"),
            true,
          ),
        ),
        about("about", "about", found.sections.description ?? found.description),
        about("installation", "installation", found.sections.installation),
        about("security", "security", found.sections.security),
      ),
    );
    redraw(
      panels("versions"),
      found.releases.length > 0
        ? releases(found, { installed: installed?.version, onInstall: installed || listLoading ? undefined : (version) => install(found, version, document.activeElement) })
        : emptyState("No releases listed"),
    );
    if (permissions) drawPermissions();
  }
  draw();
});
