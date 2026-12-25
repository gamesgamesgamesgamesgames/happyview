import type { SpaceAppAccess, SpaceDetail, SpaceRule } from "../../data/types";
import { stacked } from "../../dom/bits";
import { copyButton } from "../../dom/copy";
import { fact, h, redraw } from "../../dom/h";
import { resource, staleNotice, viewState } from "../../dom/resource";
import { formatCount } from "../../format";
import { corePaths, resolveCoreRoute, type SpaceTab } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { host, policy } from "../../dom/host";
import { memberNames } from "../../ui/memberName";
import { gateTabs, tabNav } from "../../ui/tabNav";
import { hostingPanel } from "./hostingPanel";
import { identityPanel } from "./identityPanel";
import { appAccessLabel, inspectorClosed, readsUnderGrants, ruleLabel } from "./inspector";
import { inspectorOff, recordsPanel } from "./recordsPanel";
import { SPACE_TAB_LABELS } from "./spaceIdentity";

const TABS = Object.keys(SPACE_TAB_LABELS) as SpaceTab[];

/**
 * One space (GET /admin/spaces/{id}): what it holds, its records (read
 * under an access grant), its DID, and where it's hosted. An account's
 * page shares this one's address shape, so this page steps aside for it.
 */
onInstance("[data-screen=space]", (root, instance, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const route = resolveCoreRoute(relativePath(instance));
  const header = $<HTMLElement>(".hv-page-header");
  const body = $<HTMLElement>("[data-slot=body]");
  const state = $<HTMLElement>("[data-slot=state]");
  root.hidden = route.screen === "space-account";
  $<HTMLElement>("[data-slot=not-found]").hidden = route.screen === "space";
  if (route.screen !== "space") {
    header.hidden = body.hidden = true;
    return;
  }
  const { id, tab } = route;
  const { api, basePath } = instance;
  const name = memberNames(api, signal);
  const detail = resource(
    () =>
      api.getSpace(id).catch((cause: unknown) => {
        if (inspectorClosed(cause)) return null;
        throw cause;
      }),
    draw,
    signal,
  );
  let started = false;

  TABS.forEach((key, i) => (root.querySelectorAll<HTMLAnchorElement>("[data-tabs] a.hv-tab")[i]!.dataset.path = corePaths.space(id, key)));
  tabNav($("[data-tabs]"), basePath, corePaths.space(id, tab));
  const reads = readsUnderGrants(viewing(instance).holds, policy());
  const allowed = gateTabs($("[data-tabs]"), { [corePaths.space(id, "records")]: "spaces:inspect" }, () => reads);
  if (allowed) return host().navigate(`${basePath}${allowed}`, { replace: true });
  for (const panel of root.querySelectorAll<HTMLElement>("[data-panel]")) panel.hidden = panel.dataset.panel !== tab;
  const panel = $<HTMLElement>(`[data-panel="${tab}"]`);

  function draw(): void {
    const loaded = detail.get();
    const closed = loaded.status === "ready" && loaded.data === null;
    const waiting = closed ? inspectorOff(instance) : viewState(loaded, "this space", detail.reload);
    header.hidden = body.hidden = waiting !== null;
    redraw(state, waiting ?? staleNotice(loaded, detail.reload));
    if (loaded.status !== "ready" || loaded.data === null) return;
    const { space } = loaded.data;
    $("[data-slot=title]").textContent = space.name ?? space.key;
    $("[data-slot=uri]").textContent = space.uri;
    redraw($("[data-slot=copy]"), copyButton($<HTMLTemplateElement>("template[data-copy]"), space.uri, "Copy space URI"));
    if (tab === "overview") redraw(panel, overview(loaded.data, name, basePath));
    if (started) return;
    started = true;
    if (tab === "records") recordsPanel(panel, root, instance, loaded.data, name, signal);
    else if (tab === "identity") identityPanel(panel, root, instance, space, name, signal);
    else if (tab === "hosting") hostingPanel(panel, root, instance, space, name, signal);
  }
  draw();
});

const ruleView = (rule: SpaceRule) => (rule.kind === "app" ? [ruleLabel(rule), ": ", h("span", { class: "hv-mono hv-break" }, rule.app)] : ruleLabel(rule));
const appsView = (access: SpaceAppAccess) =>
  access.kind === "allow-list" && access.allowed.length > 0
    ? [appAccessLabel(access), h("ul", { class: "hv-plain-list" }, access.allowed.map((app) => h("li", { class: "hv-mono hv-break" }, app)))]
    : appAccessLabel(access);

function overview({ space, members, collections }: SpaceDetail, name: (did: string) => Node, basePath: string): HTMLElement {
  return h(
    "div",
    { class: "hv-stack" },
    h(
      "dl",
      { class: "hv-facts" },
      fact("type", h("span", { class: "hv-mono" }, space.type)),
      fact("created by", name(space.creatorDid)),
      space.authorityDid && fact("authority", name(space.authorityDid)),
      fact("created at", stacked(space.createdAt)),
      space.description && fact("description", space.description, true),
      fact("who reads", ruleView(space.readPolicy)),
      fact("who writes", ruleView(space.writePolicy)),
      fact("apps", appsView(space.appAccess)),
    ),
    h(
      "section",
      { class: "hv-section", "aria-labelledby": "space-members" },
      h("h2", { id: "space-members", class: "hv-section-title" }, "members"),
      h("p", { class: "hv-sub" }, "Includes members added through delegated spaces."),
      members.length === 0
        ? h("p", { class: "hv-sub" }, "No members.")
        : members.map((member) =>
            h(
              "div",
              { class: "hv-setting" },
              h("a", { class: "hv-setting-label", href: `${basePath}${corePaths.spaceAccount(member.did)}` }, name(member.did)),
              h("span", { class: "hv-setting-value" }, member.write ? "reads and writes" : member.read ? "reads" : "no access"),
            ),
          ),
    ),
    h(
      "section",
      { class: "hv-section", "aria-labelledby": "space-collections" },
      h("h2", { id: "space-collections", class: "hv-section-title" }, "collections"),
      collections.length === 0 && h("p", { class: "hv-sub" }, "No records."),
      collections.map((c) =>
        h("div", { class: "hv-setting" }, h("span", { class: "hv-setting-label hv-mono" }, c.collection), h("span", { class: "hv-setting-value hv-num" }, formatCount(c.count))),
      ),
    ),
  );
}
