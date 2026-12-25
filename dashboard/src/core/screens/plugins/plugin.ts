import { icon, openDialog, selectTab } from "@happyview/design-system/behaviors";
import { AdminApiError, type AdminApi } from "../../data/api";
import { reloadInstalled, reloadPreviewed, type ReloadOutcome } from "../../data/pluginReload";
import { acceptance, hostChange, installedLexicons, newCapabilities, newLexicons, type CataloguePlugin, type InstalledPlugin, type LexiconDisposal } from "../../data/plugins";
import { timestamp } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { button, fact, h, redraw, skeleton, type Child } from "../../dom/h";
import { host } from "../../dom/host";
import { actionMenu, choiceMenu } from "../../dom/menu";
import { failed, resource, viewState, type Resource } from "../../dom/resource";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { toast } from "../../ui/toasts";
import { forgetExecutors } from "../jobs/backfill";
import { focusToolbar } from "../toolbar";
import { pluginHeader } from "./installPreview";
import { capabilityList, firstDisposal, lexiconChoices, lexiconList, notice, permissionChange, publisherIdentity, releases } from "./parts";
import { asksConsent, bindingFor, listNames, stuckChannel, USAGE_LANGUAGES, type PluginTab, type UsageLanguage, type VersionChange } from "./rules";
import { pluginSettings } from "./settings";

type Change = { change: VersionChange; allowedHosts: string[]; secrets: string[] };

/** What a reload onto a channel brings that the operator must agree to, and what it newly needs set. */
function changePreview(api: AdminApi, plugin: InstalledPlugin, channel: string, changed: () => void, signal: AbortSignal): Resource<Change> {
  return resource(
    async () => {
      const p = await api.previewPlugin({ registry: { did: plugin.registry!.did!, name: plugin.registry!.name!, channel } });
      return {
        change: {
          version: p.registry?.version ?? p.version,
          added: newCapabilities(plugin.capabilities, p.capabilities),
          hosts: hostChange(plugin, p),
          lexicons: newLexicons(plugin.shippedLexicons, p.lexicons),
          accepted: acceptance(p.capabilities, p.lexicons),
          previewDigest: p.previewDigest,
        },
        allowedHosts: p.allowedHosts,
        secrets: p.requiredSecrets.filter((s) => !plugin.requiredSecrets.some((had) => had.key === s.key)).map((s) => s.name),
      };
    },
    changed,
    signal,
  );
}

function drawChange(slot: HTMLElement, read: Resource<Change>, consent: boolean, onConsent: (on: boolean) => void): void {
  const loaded = read.get();
  if (loaded.status === "loading") return redraw(slot, skeleton("Reading the new version…", 2));
  if (loaded.status === "error") return redraw(slot, failed("the new version", loaded, read.reload));
  const { change, allowedHosts, secrets } = loaded.data;
  redraw(slot, [
    asksConsent(change) ? permissionChange({ added: change.added, hosts: change.hosts, lexicons: change.lexicons, allowedHosts, consent, onConsent }) : h("p", { class: "hv-sub" }, "It asks for no new permissions."),
    secrets.length > 0 && h("p", { class: "hv-notice" }, `It newly needs ${secrets.join(", ")}: set them under Settings afterwards.`),
  ]);
}

let usages = 0;

const withIcon = (press: HTMLButtonElement, name: "trash") => {
  press.querySelector(".hv-button-body")!.prepend(icon({ grid: 24, name }));
  return press;
};

/** How to reach a library plugin from a script, one line per language. */
function pluginUsage(section: HTMLElement, namespace: string, copy: HTMLTemplateElement, signal: AbortSignal): void {
  const segmented = section.querySelector<HTMLElement>("[data-hv-segmented]")!;
  const own = `usage-${++usages}`;
  const draw = (language: UsageLanguage) => {
    const chosen = USAGE_LANGUAGES.find((l) => l.value === language)!;
    const line = chosen.line(bindingFor(namespace), namespace);
    redraw(section.querySelector<HTMLElement>("[data-slot=usage-copy]")!, copyButton(copy, line, `Copy the ${chosen.label} line`));
    redraw(section.querySelector<HTMLElement>("[data-slot=usage-code]")!, codeView(line, chosen.label, { language }));
  };
  if (segmented.dataset.usage !== own) {
    segmented.dataset.usage = own;
    segmented.addEventListener("hv-segment-change", (event) => draw(event.detail.value as UsageLanguage), { signal });
  }
  draw((segmented.querySelector<HTMLButtonElement>("[aria-pressed=true]")?.value ?? "lua") as UsageLanguage);
}

onInstance("[data-screen=plugin]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const route = resolveCoreRoute(relativePath(instance));
  root.hidden = route.screen !== "plugin";
  if (route.screen !== "plugin") return;
  const { id } = route;
  const copy = $<HTMLTemplateElement>("template[data-copy]");
  const state = $<HTMLElement>("[data-slot=state]");
  const headerSlot = $<HTMLElement>("[data-slot=header]");
  const body = $<HTMLElement>("[data-slot=body]");
  const panel = (tab: string) => $<HTMLElement>(`[data-panel=${tab}]`);
  const updateDialog = $<HTMLDialogElement>("#plugin-update");
  const switchDialog = $<HTMLDialogElement>("#plugin-switch");
  const reloadDialog = $<HTMLDialogElement>("#plugin-reload");
  const removeDialog = $<HTMLDialogElement>("#plugin-remove");
  const droppedDialog = $<HTMLDialogElement>("#plugin-dropped");
  const titled = (dialog: HTMLDialogElement, text: string) => (dialog.querySelector<HTMLElement>(".hv-dialog-title")!.textContent = text);
  const and = (items: readonly string[]) => new Intl.ListFormat("en", { type: "conjunction" }).format(items);
  const confirmLabel = (dialog: HTMLDialogElement, text: string) => (dialog.querySelector<HTMLElement>("[data-confirm] .hv-button-body > span:last-child")!.textContent = text);

  const loaded = resource(
    async () => {
      const [list, catalogue] = await Promise.all([api.listPlugins(), api.listPluginCatalogue().catch((): CataloguePlugin[] => [])]);
      const plugin = list.plugins.find((p) => p.id === id);
      if (!plugin) throw new AdminApiError("not-found", "No plugin with that id is installed.");
      return { plugin, project: catalogue.find((c) => c.id === id && c.publisherDid === plugin.registry?.did) };
    },
    draw,
    signal,
  );

  let tab: PluginTab = "overview";
  let busy: string | null = null;
  let consent = false;
  let channel = "latest";
  let change: VersionChange | null = null;
  let dependents: string[] | null = null;
  // What becomes of each lexicon the removal takes, and any the instance named beyond those (a dependent's).
  let disposals: Partial<Record<string, LexiconDisposal>> = {};
  let dropping: Partial<Record<string, LexiconDisposal>> = {};
  let named: string[] = [];
  const viewer = viewing(instance);
  const may = {
    keep: viewer.holds("lexicons:create"),
    remove: viewer.holds("lexicons:delete") && viewer.holds("records:delete") && viewer.holds("records:delete-collection"),
  };
  const undecided = () => {
    const data = current();
    return data ? [...new Set([...installedLexicons(data.plugin), ...named])] : named;
  };
  const chosen = (from: Partial<Record<string, LexiconDisposal>>) =>
    Object.fromEntries(Object.entries(from).filter((entry): entry is [string, LexiconDisposal] => entry[1] !== undefined));
  let reloadConsent: Extract<ReloadOutcome, { kind: "consent" }> | null = null;
  let previewing = new AbortController();
  let settingsShape = "";
  let settings = new AbortController();
  signal.addEventListener("abort", () => (previewing.abort(), settings.abort()), { once: true });

  const current = () => {
    const read = loaded.get();
    return read.status === "ready" ? read.data : null;
  };

  // A notice's link goes away on its own tab, so focus moves to the panel it opened.
  const openTab = (next: PluginTab) => {
    selectTab($(`#plugin-tab-${next}`));
    $<HTMLElement>(`#plugin-tab-${next}-panel`).focus();
  };
  root.addEventListener(
    "hv-tab-change",
    (event) => {
      const key = event.detail.tab.id.replace("plugin-tab-", "");
      if (key === tab || !["overview", "versions", "permissions", "settings"].includes(key)) return;
      tab = key as PluginTab;
      drawNotices();
    },
    { signal },
  );

  const done = (text: string) => {
    forgetExecutors(api);
    toast(text);
    loaded.reload();
  };
  const run = async (label: string, work: () => Promise<unknown>, text: string) => {
    busy = label;
    draw();
    try {
      await work();
      if (!signal.aborted) done(text);
    } catch (cause) {
      if (!signal.aborted) toast(cause instanceof Error ? cause.message : "That didn't work. Try again.", "error");
    } finally {
      busy = null;
      draw();
    }
  };

  const reload = async (plugin: InstalledPlugin, opener: Element | null) => {
    busy = "reload";
    draw();
    try {
      const outcome = await reloadInstalled(api, plugin);
      if (signal.aborted) return;
      if (outcome.kind === "consent") {
        consent = false;
        reloadConsent = outcome;
        drawReload();
        openDialog(reloadDialog, opener);
        return;
      }
      done("Reloaded.");
    } catch (cause) {
      if (!signal.aborted) toast(cause instanceof Error ? cause.message : "That didn't work. Try again.", "error");
    } finally {
      busy = null;
      draw();
    }
  };

  const preview = (plugin: InstalledPlugin, on: string, slot: HTMLElement) => {
    previewing.abort();
    previewing = new AbortController();
    change = null;
    const own = AbortSignal.any([signal, previewing.signal]);
    const read = changePreview(api, plugin, on, () => {
      if (own.aborted) return;
      const ready = read.get();
      change = ready.status === "ready" ? ready.data.change : null;
      paint();
    }, own);
    const paint = () =>
      drawChange(slot, read, consent, (on) => {
        consent = on;
      });
    paint();
  };

  const startUpdate = (opener: Element | null) => {
    const data = current();
    if (!data) return;
    const { plugin, project } = data;
    consent = false;
    const on = plugin.registry?.channel ?? "latest";
    titled(updateDialog, `Update ${plugin.name} to ${plugin.latestVersion ?? ""}?`);
    const preview$ = h("div", { class: "hv-slot" });
    redraw(updateDialog.querySelector<HTMLElement>("[data-slot=body]")!, [
      h("p", null, `${plugin.version} → ${plugin.latestVersion} on the ${on} channel.`),
      preview$,
      plugin.pendingReleases.length > 0 && releases({ channels: project?.channels ?? {}, releases: plugin.pendingReleases }, { level: 3 }),
    ]);
    preview(plugin, on, preview$);
    openDialog(updateDialog, opener);
  };

  const drawSwitch = () => {
    const data = current();
    if (!data) return;
    const { plugin, project } = data;
    const channels = project ? Object.entries(project.channels) : [];
    redraw(
      switchDialog.querySelector<HTMLElement>("[data-slot=channel]")!,
      choiceMenu({
        id: "plugin-channel",
        labelledby: "plugin-channel-label",
        value: channel,
        fill: true,
        options: channels.map(([key, c]) => ({ value: key, label: `${key} (${c.version})` })),
        onSelect: (next) => {
          channel = next;
          consent = false;
          drawSwitch();
          preview(plugin, channel, switchDialog.querySelector<HTMLElement>("[data-slot=change]")!);
        },
      }),
    );
  };

  const startSwitch = (opener: Element | null) => {
    const data = current();
    if (!data) return;
    const { plugin, project } = data;
    const channels = project ? Object.entries(project.channels) : [];
    channel = plugin.registry?.channel ?? (project?.channels.latest ? "latest" : channels[0]![0]);
    consent = false;
    titled(switchDialog, `Switch ${plugin.name}'s channel`);
    drawSwitch();
    preview(plugin, channel, switchDialog.querySelector<HTMLElement>("[data-slot=change]")!);
    openDialog(switchDialog, opener);
  };

  const drawReload = () => {
    const data = current();
    if (!data || !reloadConsent) return;
    titled(reloadDialog, `Reload ${data.plugin.name}?`);
    const press = reloadDialog.querySelector<HTMLElement>("[data-confirm]")!;
    press.setAttribute("aria-disabled", String(!consent));
    redraw(reloadDialog.querySelector<HTMLElement>("[data-slot=body]")!, [
      h("p", null, reloadConsent.added.length ? "Its manifest now asks for permissions it doesn't have." : reloadConsent.lexicons.length ? "Its manifest now ships other lexicons." : "Its manifest now reaches other hosts."),
      permissionChange({
        added: reloadConsent.added,
        hosts: reloadConsent.hosts,
        lexicons: reloadConsent.lexicons,
        allowedHosts: reloadConsent.preview.allowedHosts,
        consent,
        onConsent: (on) => {
          consent = on;
          press.setAttribute("aria-disabled", String(!consent));
        },
      }),
    ]);
  };

  const drawRemove = () => {
    const data = current();
    if (!data) return;
    titled(removeDialog, dependents ? `Remove ${data.plugin.name} and the plugins that need it?` : `Remove ${data.plugin.name}?`);
    confirmLabel(removeDialog, dependents ? "Remove all" : "Remove plugin");
    removeDialog.querySelector<HTMLElement>("[data-slot=body]")!.textContent = dependents
      ? `${dependents.join(", ")} depend on it and are removed too.`
      : "Scripts that use it stop working. Its secrets are kept, should it be installed again.";
    const lexicons = undecided();
    for (const l of lexicons) disposals[l] ??= firstDisposal(may);
    redraw($("#plugin-remove [data-slot=lexicons]"), lexicons.length ? lexiconChoices(lexicons, disposals, may) : null);
  };

  const drawDropped = () => {
    const data = current();
    if (!data) return;
    const { droppedLexicons } = data.plugin;
    for (const l of droppedLexicons) dropping[l] ??= firstDisposal(may);
    redraw(
      $("#plugin-dropped [data-slot=lexicons]"),
      lexiconChoices(droppedLexicons, dropping, may, "This version no longer ships these lexicons. Keep each one as your own, or remove it with the records indexed under it."),
    );
  };

  confirming(
    updateDialog,
    async () => {
      const plugin = current()!.plugin;
      if (!change) throw new Error("Still reading the new version. Try again in a moment.");
      if (asksConsent(change) && !consent) throw new Error("Allow its changes to update.");
      await api.reloadPlugin(plugin.id, { registry: { expectedVersion: change.version }, accepted: change.accepted, previewDigest: change.previewDigest });
      done(`Updated ${plugin.name} to ${change.version}.`);
    },
    {},
    signal,
  );
  confirming(
    switchDialog,
    async () => {
      const { plugin, project } = current()!;
      if (!project?.channels[channel]?.installable) throw new Error(`The ${channel} channel points at a version that can't be installed.`);
      if (!change) throw new Error("Still reading that channel. Try again in a moment.");
      if (asksConsent(change) && !consent) throw new Error("Allow its changes to switch.");
      await api.reloadPlugin(plugin.id, { registry: { channel, expectedVersion: change.version }, accepted: change.accepted, previewDigest: change.previewDigest });
      done(`${plugin.name} now follows ${channel} at ${change.version}.`);
    },
    {},
    signal,
  );
  confirming(
    reloadDialog,
    async () => {
      if (!reloadConsent || !consent) return;
      await reloadPreviewed(api, current()!.plugin.id, reloadConsent.preview);
      done("Reloaded.");
    },
    {},
    signal,
  );
  confirming(
    removeDialog,
    async () => {
      try {
        await api.removePlugin(id, { force: Boolean(dependents), lexicons: chosen(disposals) });
        forgetExecutors(api);
        host().navigate(`${basePath}${corePaths.plugins()}`);
      } catch (cause) {
        if (cause instanceof AdminApiError && cause.code === "HasDependents") {
          dependents = cause.issues.map((i) => i.path);
          drawRemove();
          throw new Error(cause.message);
        }
        if (cause instanceof AdminApiError && cause.code === "LexiconsUndecided") {
          named = [...new Set([...named, ...cause.issues.map((i) => i.path)])];
          drawRemove();
          throw new Error(cause.message);
        }
        throw cause;
      }
    },
    { after: focusToolbar, ready: () => undecided().every((l) => disposals[l] !== undefined) },
    signal,
  );
  confirming(
    droppedDialog,
    async () => {
      const plugin = current()!.plugin;
      await api.releaseDroppedLexicons(plugin.id, chosen(dropping));
      done(plugin.droppedLexicons.length === 1 ? "Saved your choice." : "Saved your choices.");
    },
    { ready: () => current()?.plugin.droppedLexicons.some((l) => dropping[l] !== undefined) ?? false },
    signal,
  );
  for (const dialog of [updateDialog, switchDialog]) dialog.addEventListener("close", () => (previewing.abort(), (change = null)), { signal });
  reloadDialog.addEventListener("close", () => (reloadConsent = null), { signal });

  function drawNotices(): void {
    const data = current();
    if (!data) return;
    const { plugin } = data;
    const fromRegistry = Boolean(plugin.registry?.did && !plugin.registry.unresolved);
    const updatable = plugin.updateAvailable && plugin.latestInstallable && fromRegistry;
    const link = (label: string, onclick: (event: Event) => void) => h("button", { type: "button", class: "hv-link-button", onclick }, label);
    const reason = plugin.registry?.installedReason ? `: ${plugin.registry.installedReason}` : "";
    const changes = viewer.holds("plugins:create");
    const beyond = plugin.beyondConsent;
    const reviewReload = (label: string) => changes && link(label, (event) => void reload(plugin, event.currentTarget as Element));
    const dropped = plugin.droppedLexicons;
    const stuck = stuckChannel(plugin);
    const notices: Child[] = [
      !plugin.loaded &&
        notice(
          [
            beyond.length ? `Not loaded. It needs ${and(beyond)} to start, which you haven't accepted. ` : "Not loaded. It failed to load when HappyView started. ",
            plugin.recordScripts.length > 0 && "Its record scripts don't run until it loads. ",
            reviewReload(beyond.length ? "Review and reload" : "Reload"),
          ],
          true,
        ),
      plugin.loaded &&
        beyond.length > 0 &&
        notice([`Its manifest now asks for ${and(beyond)}, which you haven't accepted. It runs without them until you reload it and accept them. `, reviewReload("Review and reload")]),
      dropped.length > 0 &&
        notice([
          `This version no longer ships ${and(dropped)}, which it installed. ${dropped.length === 1 ? "It stays" : "They stay"} in use until you keep or remove ${dropped.length === 1 ? "it" : "them"}. `,
          changes &&
            (may.keep || may.remove) &&
            link("Keep or remove", (event) => {
              dropping = {};
              titled(droppedDialog, dropped.length === 1 ? `Keep or remove ${dropped[0]}?` : `Keep or remove ${dropped.length} lexicons?`);
              drawDropped();
              openDialog(droppedDialog, event.currentTarget as Element);
            }),
        ]),
      plugin.registry?.installedState === "retired"
        ? notice(
            [
              `This version is retired by its publisher${reason}. `,
              updatable ? link(`Update to ${plugin.latestVersion}`, (event) => startUpdate(event.currentTarget as Element)) : tab !== "versions" && link("See versions", () => openTab("versions")),
            ],
            true,
          )
        : plugin.registry?.installedState === "deprecated"
          ? notice(`This version is deprecated${reason}.`)
          : plugin.registry?.installedState === "unavailable" && notice(`This version is no longer available from the registry${reason}. It keeps running, but it can't be reloaded from the registry.`),
      updatable &&
        plugin.registry?.installedState !== "retired" &&
        notice([`${plugin.latestVersion} is out${plugin.registry?.channel ? ` on the ${plugin.registry.channel} channel` : ""}. `, tab !== "versions" && link("See what's new", () => openTab("versions"))]),
      plugin.requiredSecrets.length > 0 &&
        !plugin.secretsConfigured &&
        notice([`Needs configuration: ${listNames(plugin.requiredSecrets)}. `, tab !== "settings" && link("Open Settings", () => openTab("settings"))], true),
      plugin.registry?.unresolved && notice("Installed from a URL the registry doesn't know, so it isn't offered updates."),
      stuck && notice(stuck),
    ];
    redraw($("[data-slot=notices]"), notices);
  }

  function draw(): void {
    if (signal.aborted) return;
    const read = loaded.get();
    const waiting = read.status === "loading" ? skeleton("Loading this plugin…", 4) : viewState(read, "this plugin", loaded.reload);
    if (waiting || read.status !== "ready") {
      body.hidden = true;
      redraw(headerSlot, null);
      redraw(state, waiting);
      return;
    }
    redraw(state, null);
    body.hidden = false;
    const { plugin, project } = read.data;
    const fromRegistry = Boolean(plugin.registry?.did && !plugin.registry.unresolved);
    const updatable = plugin.updateAvailable && plugin.latestInstallable && fromRegistry;
    const channels = project ? Object.entries(project.channels) : [];
    const more = h("div", { class: "hv-menu" });
    actionMenu({
      id: "plugin-more",
      label: busy ? [h("span", { class: "hv-spinner", "aria-hidden": "true" }), "More"] : "More",
      appearance: "button",
      into: more,
      items: [
        // A pinned install can follow a channel again, even a project's only one (review, Dec 3).
        ...(fromRegistry && (channels.length > 1 || (channels.length > 0 && plugin.registry?.channel == null))
          ? [{ label: "Switch channel", disabled: busy !== null, onSelect: () => startSwitch($("#plugin-more-button")) }]
          : []),
        ...(updatable ? [] : [{ label: "Check for update", disabled: busy !== null, onSelect: () => void run("check", () => api.checkPluginUpdate(plugin.id), "Checked for updates.") }]),
        { label: "Reload", disabled: busy !== null, onSelect: () => void reload(plugin, $("#plugin-more-button")) },
      ],
    });
    if (busy) $("#plugin-more-button").setAttribute("aria-busy", "true");
    redraw(
      headerSlot,
      pluginHeader({
        title: plugin.name,
        subtitle: plugin.id,
        copy,
        actions: [
          updatable &&
            button({ variant: "primary", "data-keep": "plugin-update", "data-needs": "plugins:create", onclick: (event: Event) => startUpdate(event.currentTarget as Element) }, `Update to ${plugin.latestVersion}`),
          viewer.holds("plugins:create") && more,
          withIcon(
            button(
              {
                variant: "danger",
                "data-keep": "plugin-remove",
                "data-needs": "plugins:delete",
                onclick: (event: Event) => {
                  dependents = null;
                  disposals = {};
                  named = [];
                  drawRemove();
                  openDialog(removeDialog, event.currentTarget as Element);
                },
              },
              "Remove",
            ),
            "trash",
          ),
        ],
      }),
    );
    drawNotices();
    redraw(
      panel("overview"),
      h(
        "dl",
        { class: "hv-facts" },
        fact("Version", plugin.version),
        fact("Type", plugin.type),
        plugin.namespace && fact("Namespace", plugin.namespace),
        fact(
          "Source",
          fromRegistry
            ? h(
                "span",
                { class: "hv-inline" },
                h(
                  "span",
                  null,
                  "Plugin registry",
                  plugin.registry?.channel ? `, ${plugin.registry.channel} channel` : plugin.registry ? `, pinned to ${plugin.version}: it won't update until it follows a channel again` : "",
                ),
              )
            : h("span", { class: "hv-mono hv-break" }, plugin.url ?? plugin.source),
        ),
        plugin.sha256 && fact("SHA-256", h("span", { class: "hv-mono hv-break" }, plugin.sha256), true),
        plugin.registry?.did && fact("Publisher", publisherIdentity(api, plugin.registry.did, Boolean(project?.official), signal), true),
        plugin.loadedAt && fact("Loaded", timestamp(plugin.loadedAt)),
        plugin.allowedHosts.length > 0 && fact("Reaches", plugin.allowedHosts.join(", ")),
        plugin.description && fact("Description", plugin.description, true),
        plugin.dependencies.length > 0 && fact("Depends on", plugin.dependencies.map((d) => `${d.id} ${d.version}`).join(", "), true),
      ),
    );
    // Trezy (Dec 2): the old details page's usage, how a script reaches a library plugin (#88 review).
    const usage = $<HTMLElement>("[data-slot=usage]");
    usage.hidden = !(plugin.type === "library" && plugin.namespace);
    if (!usage.hidden) pluginUsage(usage, plugin.namespace!, copy, signal);
    redraw(panel("versions"), releases({ channels: project?.channels ?? {}, releases: project?.releases.length ? project.releases : plugin.pendingReleases }, { installed: plugin.version }));
    redraw(panel("permissions"), [
      capabilityList(plugin.capabilities),
      lexiconList(plugin.shippedLexicons),
      plugin.recordScripts.length > 0 &&
        h(
          "section",
          { class: "hv-section", "aria-label": "record scripts" },
          h("h2", { class: "hv-section-title" }, "record scripts"),
          h("p", { class: "hv-sub" }, "Its own script hears these collections' record events before yours."),
          h("p", { class: "hv-mono hv-break" }, plugin.recordScripts.join(", ")),
        ),
    ]);
    // Settings keep what's typed through a reload that doesn't change what they edit.
    const shape = JSON.stringify([plugin.version, plugin.loaded, plugin.requiredSecrets, plugin.secretsConfigured, plugin.capabilities.declared.map((c) => c.name)]);
    if (shape !== settingsShape) {
      settingsShape = shape;
      settings.abort();
      settings = new AbortController();
      pluginSettings(panel("settings"), api, plugin, viewer.holds("plugins:create"), loaded.reload, AbortSignal.any([signal, settings.signal]));
    }
  }
  draw();
});
