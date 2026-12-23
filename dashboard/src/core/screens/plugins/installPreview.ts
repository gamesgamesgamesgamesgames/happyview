import { icon, openDialog } from "@happyview/design-system/behaviors";
import type { AdminApi } from "../../data/api";
import { capabilitiesByRisk, type CataloguePlugin, type PluginOrigin, type PluginPreview } from "../../data/plugins";
import { badge } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { ariaDisabled, button, fact, h, loading, redraw, skeleton, type Child } from "../../dom/h";
import { host } from "../../dom/host";
import { failed, resource } from "../../dom/resource";
import { corePaths } from "../../routes";
import { toast } from "../../ui/toasts";
import { forgetExecutors } from "../jobs/backfill";
import { capabilityList, consentBox, notice, publisherIdentity, thirdPartyWarning } from "./parts";
import { defaultChannel, installBlocked, installPlan } from "./rules";

const titleIcon = () => {
  const glyph = icon({ grid: 24, name: "puzzle" });
  glyph.classList.add("hv-page-title-icon");
  return glyph;
};

/** A plugin's heading: the page's, or, in a sheet whose head names the kind, a level lower (review, Dec 2). */
export function pluginHeader({
  title,
  subtitle,
  copy,
  sheet = false,
  meta,
  actions,
}: {
  title: string;
  subtitle: string;
  copy: HTMLTemplateElement;
  sheet?: boolean;
  meta?: Child;
  actions?: Child;
}): HTMLElement {
  return h(
    "header",
    { class: sheet ? "hv-page-header hv-page-header--sheet" : "hv-page-header" },
    h(
      "div",
      { class: "hv-page-heading" },
      sheet ? h("h3", { class: "hv-sheet-page-title" }, title) : h("h1", { class: "hv-page-title" }, titleIcon(), h("span", null, title)),
      h("p", { class: "hv-page-subtitle" }, h("span", { class: "hv-mono" }, subtitle), copyButton(copy, subtitle, "Copy")),
      meta && h("div", { class: "hv-page-meta" }, meta),
    ),
    actions && h("div", { class: "hv-page-actions" }, actions),
  );
}

export type InstallContext = {
  api: AdminApi;
  basePath: string;
  /** The registry project, with its publisher and id; none for a URL. */
  project?: CataloguePlugin;
  manifest?: string;
  /** A version chosen on its card (Trezy, Dec 3); otherwise the default channel's. */
  version?: string;
  copy: HTMLTemplateElement;
  /** The sheet's footer, for the consent and Install; on a page they end the preview. */
  foot?: HTMLElement;
  /** Asks before installing from a third party or a URL. */
  confirm: HTMLDialogElement;
  sheet?: boolean;
};

let lists = 0;

/**
 * Installing a plugin: what it is, what it may do, and the consent to that.
 * Installing grants exactly what the preview shows, after an explicit yes
 * when it asks for anything. A registry project installs on its default
 * channel, or a version chosen from its older ones, which pins.
 */
export function installPreview(slot: HTMLElement, ctx: InstallContext, signal: AbortSignal): void {
  const { api, basePath, project, manifest } = ctx;
  const did = project?.publisherDid ?? "";
  const name = project?.id ?? "";
  const channel = project ? defaultChannel(project) : "latest";
  const listId = `install-versions-${++lists}`;
  let version = ctx.version;
  let picking = false;
  let versionQuery = "";
  let consent = false;
  let installing = false;
  let failure: string | null = null;
  let previewed: PluginPreview | null = null;
  const foot = ctx.foot ?? h("div", { class: "hv-dialog-actions" });

  const plan = () => installPlan(project, channel, version);
  const source = (): PluginOrigin => {
    if (manifest) return { url: manifest };
    const p = plan();
    return { registry: p.pinned ? { did, name, version: p.version! } : { did, name, channel: p.channel } };
  };

  let run = new AbortController();
  signal.addEventListener("abort", () => run.abort(), { once: true });
  let preview = read();
  function read() {
    run.abort();
    run = new AbortController();
    const own = AbortSignal.any([signal, run.signal]);
    return resource(() => api.previewPlugin(source()), draw, own);
  }

  const install = async () => {
    const p = previewed!;
    const current = plan();
    const caps = capabilitiesByRisk(p.capabilities);
    const installed = await api.installPlugin(
      manifest
        ? { url: manifest, sha256: p.sha256 }
        : { registry: current.pinned ? { did, name, version: current.version! } : { did, name, channel: current.channel, expectedVersion: p.registry?.version ?? p.version } },
      caps.map((c) => c.name),
    );
    forgetExecutors(api);
    toast(`Installed ${installed.name} ${installed.version}.`);
    host().navigate(`${basePath}${corePaths.plugin(installed.id)}`);
  };

  const press = button({ variant: "primary" }, "Install");
  press.addEventListener(
    "click",
    () => {
      if (press.getAttribute("aria-disabled") === "true" || !previewed) return;
      if (project?.official) {
        installing = true;
        failure = null;
        draw();
        install().catch((cause: unknown) => {
          if (signal.aborted) return;
          failure = cause instanceof Error ? cause.message : "It didn't install. Try again.";
          installing = false;
          draw();
        });
        return;
      }
      const p = previewed;
      ctx.confirm.querySelector<HTMLElement>(".hv-dialog-title")!.textContent = `Install ${p.name} from ${project ? "a third-party publisher" : "a URL"}?`;
      ctx.confirm.querySelector<HTMLElement>("[data-slot=body]")!.textContent = project?.publisherDid
        ? `HappyProto didn't publish it: ${project.publisherDid} did. It runs on this instance with the permissions above.`
        : `It's fetched from ${manifest} and runs on this instance with the permissions above.`;
      ctx.confirm.querySelector<HTMLElement>("[data-confirm] .hv-button-body > span:last-child")!.textContent = `Install ${p.name}`;
      openDialog(ctx.confirm, press);
    },
    { signal },
  );
  confirming(ctx.confirm, install, {}, signal);

  const choose = (next: string | undefined) => {
    version = next;
    consent = false;
    preview = read();
    draw();
  };

  function versions(p: PluginPreview): Child {
    if (!project || project.releases.length <= 1) return null;
    const current = plan();
    const shown = current.older.filter((r) => !versionQuery.trim() || r.version.includes(versionQuery.trim()));
    const count = h("p", { class: "hv-sub", role: "status" }, `${shown.length} ${shown.length === 1 ? "version" : "versions"}`);
    const radios = h(
      "ul",
      { class: "hv-check-list" },
      shown.map((r) =>
        h(
          "li",
          null,
          h(
            "label",
            { class: "hv-check" },
            // Arrow keys move through the radios: choosing doesn't close the list (review, Dec 3).
            h("input", { type: "radio", name: `${listId}-version`, checked: r.version === version, "data-keep": `${listId}-${r.version}`, onchange: () => choose(r.version) }),
            h("span", { class: "hv-mono" }, r.version),
            " ",
            h("span", { class: "hv-sub" }, r.channel),
          ),
        ),
      ),
    );
    return h(
      "div",
      { class: "hv-stack" },
      h(
        "p",
        { class: "hv-inline" },
        h(
          "span",
          null,
          current.pinned
            ? ["Installing ", h("span", { class: "hv-mono" }, current.version!), ", an older version."]
            : [`Installing the ${current.channel} version, `, h("span", { class: "hv-mono" }, p.registry?.version ?? p.version), "."],
        ),
        (current.channel !== channel || current.pinned) && h("button", { type: "button", class: "hv-link-button", onclick: () => choose(undefined) }, `Use the ${channel} version`),
        current.older.length > 0 &&
          h(
            "button",
            {
              type: "button",
              class: "hv-link-button",
              "aria-expanded": String(picking),
              "aria-controls": listId,
              "data-keep": `${listId}-toggle`,
              onclick: () => {
                picking = !picking;
                draw();
              },
            },
            "Older versions",
          ),
      ),
      current.pinned && notice(`Pinned to ${current.version}: HappyView won't offer updates. Switch channel on the plugin's page to follow one again.`),
      picking &&
        h(
          "div",
          { id: listId, class: "hv-stack" },
          h(
            "div",
            { class: "hv-field hv-search", "data-hv-search": true },
            h("label", { for: `${listId}-search`, class: "hv-field-label" }, "Search versions"),
            h(
              "div",
              { class: "hv-search-box" },
              h("input", {
                id: `${listId}-search`,
                type: "search",
                class: "hv-input hv-input--search",
                autocomplete: "off",
                value: versionQuery,
                "data-keep": `${listId}-search`,
                oninput: (event: Event) => {
                  versionQuery = (event.currentTarget as HTMLInputElement).value;
                  draw();
                },
              }),
            ),
          ),
          count,
          h("fieldset", { class: "hv-section" }, h("legend", { class: "hv-visually-hidden" }, "Older versions"), radios),
        ),
    );
  }

  function draw(): void {
    if (signal.aborted) return;
    const loaded = preview.get();
    if (loaded.status !== "ready") {
      previewed = null;
      redraw(slot, loaded.status === "loading" ? skeleton("Reading the plugin…", 4) : failed("this plugin", loaded, () => (preview = read())));
      redraw(foot, null);
      return;
    }
    const p = loaded.data;
    previewed = p;
    const current = plan();
    const caps = capabilitiesByRisk(p.capabilities);
    const chosen = current.pinned ? undefined : project?.channels[current.channel];
    const blocked = installBlocked(project, channel, chosen);
    redraw(slot, [
      pluginHeader({ title: p.name, subtitle: p.id, copy: ctx.copy, sheet: ctx.sheet }),
      h(
        "div",
        { class: "hv-stack" },
        blocked && notice(blocked, true),
        !project?.official && thirdPartyWarning(!project),
        (project?.lifecycleState === "deprecated" || chosen?.state === "deprecated") && notice("Deprecated by its publisher. It still installs."),
        versions(p),
        h(
          "dl",
          { class: "hv-facts" },
          fact(
            "Publisher",
            project?.publisherDid
              ? publisherIdentity(api, project.publisherDid, project.official, signal)
              : h("span", { class: "hv-inline" }, h("span", { class: "hv-mono hv-break" }, manifest ?? ""), badge("not from the registry", "warning")),
            true,
          ),
          fact("Version", p.registry?.version ?? p.version),
          fact("Type", p.type),
          p.namespace && fact("Namespace", p.namespace),
          p.description && fact("Description", p.description, true),
          p.requiredSecrets.length > 0 && fact("Needs", p.requiredSecrets.map((secret) => secret.name).join(", "), true),
          p.dependencies.length > 0 && fact("Depends on", p.dependencies.map((d) => `${d.id} ${d.version}`).join(", "), true),
        ),
        h(
          "section",
          { class: "hv-section", "aria-labelledby": `${listId}-caps` },
          h("h2", { id: `${listId}-caps`, class: "hv-section-title" }, "permissions"),
          h("p", { class: "hv-sub" }, "Installing grants exactly this and nothing more."),
          capabilityList(p.capabilities, { allowedHosts: p.allowedHosts }),
        ),
        failure && h("p", { class: "hv-field-error", role: "alert" }, failure),
        !ctx.foot && foot,
      ),
    ]);
    press.querySelector(".hv-button-body > span:last-child")!.textContent = `Install ${version ? `${p.name} ${version}` : p.name}`;
    loading(press, installing);
    ariaDisabled(press, installing || Boolean(blocked) || (caps.length > 0 && !consent));
    // Trezy (Dec 3): the consent and the button it unlocks, side by side in the sheet's footer.
    redraw(
      foot,
      h(
        "div",
        { class: "hv-footer-split" },
        caps.length > 0
          ? consentBox("Allow these permissions", consent, (on) => {
              consent = on;
              ariaDisabled(press, installing || Boolean(blocked) || !consent);
            })
          : h("span"),
        press,
      ),
    );
  }
}
