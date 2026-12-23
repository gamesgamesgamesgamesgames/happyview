import type { SpaceDetail } from "../../data/types";
import { stacked } from "../../dom/bits";
import { copyButton } from "../../dom/copy";
import { fact, h, redraw } from "../../dom/h";
import { resource, staleNotice, viewState } from "../../dom/resource";
import { formatCount } from "../../format";
import { corePaths, resolveCoreRoute, type SpaceTab } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { memberNames } from "../../ui/memberName";
import { tabNav } from "../../ui/tabNav";
import { hostingPanel } from "./hostingPanel";
import { identityPanel } from "./identityPanel";
import { SPACE_TAB_LABELS } from "./spaceIdentity";

const TABS = Object.keys(SPACE_TAB_LABELS) as SpaceTab[];

/**
 * One space (GET /admin/spaces/{id}): what it holds, its DID, and where
 * it's hosted. Reading a space's records needs an access grant (the
 * inspector), which isn't built yet.
 */
onInstance("[data-screen=space]", (root, instance, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const route = resolveCoreRoute(relativePath(instance));
  const header = $<HTMLElement>(".hv-page-header");
  const body = $<HTMLElement>("[data-slot=body]");
  const state = $<HTMLElement>("[data-slot=state]");
  $<HTMLElement>("[data-slot=not-found]").hidden = route.screen === "space";
  if (route.screen !== "space") {
    header.hidden = body.hidden = true;
    return;
  }
  const { id, tab } = route;
  const { api, basePath } = instance;
  const name = memberNames(api, signal);
  const detail = resource(() => api.getSpace(id), draw, signal);
  let started = false;

  TABS.forEach((key, i) => (root.querySelectorAll<HTMLAnchorElement>("[data-tabs] a.hv-tab")[i]!.dataset.path = corePaths.space(id, key)));
  tabNav($("[data-tabs]"), basePath, corePaths.space(id, tab));
  for (const panel of root.querySelectorAll<HTMLElement>("[data-panel]")) panel.hidden = panel.dataset.panel !== tab;
  const panel = $<HTMLElement>(`[data-panel="${tab}"]`);

  function draw(): void {
    const loaded = detail.get();
    const waiting = viewState(loaded, "this space", detail.reload);
    header.hidden = body.hidden = waiting !== null;
    redraw(state, waiting ?? staleNotice(loaded, detail.reload));
    if (loaded.status !== "ready") return;
    const { space } = loaded.data;
    $("[data-slot=title]").textContent = space.name ?? space.key;
    $("[data-slot=uri]").textContent = space.uri;
    redraw($("[data-slot=copy]"), copyButton($<HTMLTemplateElement>("template[data-copy]"), space.uri, "Copy space URI"));
    if (tab === "overview") redraw(panel, overview(loaded.data, name));
    if (started) return;
    started = true;
    if (tab === "identity") identityPanel(panel, root, instance, space, name, signal);
    else if (tab === "hosting") hostingPanel(panel, root, instance, space, name, signal);
  }
  draw();
});

function overview({ space, members, collections }: SpaceDetail, name: (did: string) => Node): HTMLElement {
  return h(
    "div",
    { class: "hv-stack" },
    h(
      "dl",
      { class: "hv-facts" },
      fact("type", space.type),
      fact("created by", space.creatorDid),
      fact("created at", stacked(space.createdAt)),
      space.description && fact("description", space.description, true),
    ),
    h(
      "section",
      { class: "hv-section", "aria-labelledby": "space-members" },
      h("h2", { id: "space-members", class: "hv-section-title" }, "members"),
      members.map((member) =>
        h(
          "div",
          { class: "hv-setting" },
          h("span", { class: "hv-setting-label" }, name(member.did)),
          h("span", { class: "hv-setting-value" }, member.write ? "reads and writes" : member.read ? "reads" : "no access"),
        ),
      ),
    ),
    h(
      "section",
      { class: "hv-section", "aria-labelledby": "space-collections" },
      h("h2", { id: "space-collections", class: "hv-section-title" }, "records"),
      collections.map((c) =>
        h("div", { class: "hv-setting" }, h("span", { class: "hv-setting-label hv-mono" }, c.collection), h("span", { class: "hv-setting-value hv-num" }, formatCount(c.count))),
      ),
    ),
  );
}
