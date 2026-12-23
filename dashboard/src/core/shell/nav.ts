import type { Icon24Name } from "@happyview/design-system/behaviors";
import { corePaths } from "../routes";

/**
 * The sidebar as data, extending the dashboard's NavGroup model
 * (src/shell/nav.ts): a group is a label and items, an item without a `to`
 * is not built yet. Groups gain an `id`, so a host can insert or replace one,
 * and a group can be collapsible.
 *
 * HappyProto adds its own items through the slots (Overview; Project,
 * Domains, Usage and Billing under Settings); core never names them.
 */

/** A design system icon, or a host's own as the inner markup of a 24-unit SVG. */
export type NavIcon = Icon24Name | { svg: string };

/** A count or word after an item, with what it means for screen readers. */
export type NavBadge = { text: string; label: string; tone: "accent" | "danger" };

/** `to` is a page here; `href` opens another site in a new tab. `needs` hides it from a viewer without that permission. */
export type ShellNavItem = { title: string; icon: NavIcon; needs?: string; badge?: NavBadge } & ({ to?: string; href?: never } | { href: string; to?: never });
export type ShellNavGroup = {
  id: string;
  label: string;
  items: ShellNavItem[];
  collapsible?: boolean;
  /** Its label is for screen readers only (Overview stands alone). */
  headless?: boolean;
};

/** A host item under Settings, placed after one of core's ("general" or "team"), or at the end. */
export type SlotItem = ShellNavItem & { after?: "general" | "team" };

/** What the host adds to core's sidebar (src/core never names HappyProto's pages). */
export type NavSlots = {
  /** The Overview item's address; core has no Overview of its own. */
  overview?: string;
  /** Host items under Settings, such as HappyProto's Project, Domains, Usage and Billing. */
  settings?: SlotItem[];
  /** Host items first under Metrics, such as HappyProto's Deployments. */
  metrics?: ShellNavItem[];
  /** Core items the instance can't use now: Spaces while its inspector is off. */
  hide?: "spaces"[];
  /** What waits on a core item: plugin updates, unresolved dead letters under Scripts. */
  badges?: Partial<Record<"plugins" | "scripts", NavBadge>>;
};

/** Core's Settings items with the host's placed among them, keeping the host's order. */
export function placeSettings(core: { id: "general" | "team"; item: ShellNavItem }[], slot: SlotItem[] = []): ShellNavItem[] {
  const strip = ({ after: _after, ...item }: SlotItem): ShellNavItem => item;
  const placed: ShellNavItem[] = [];
  for (const { id, item } of core) {
    placed.push(item, ...slot.filter((s) => s.after === id).map(strip));
  }
  return [...placed, ...slot.filter((s) => !s.after).map(strip)];
}

/**
 * Trezy's page architecture for HappyUI: Overview, then Data, Integrations,
 * Metrics and Settings. Sub-pages (a lexicon's tabs, Scripts' ENV Vars,
 * Dead Letters and Performance, API's Clients, Keys and XRPC Proxy) are
 * tabs on their page, not sidebar items.
 */
export function coreNav(basePath: string, slots: NavSlots = {}): ShellNavGroup[] {
  const at = (path: string) => `${basePath}${path}`;
  return [
    { id: "overview", label: "Overview", headless: true, items: [{ title: "Overview", icon: "gauge", to: slots.overview }] },
    {
      id: "data",
      label: "Data",
      collapsible: true,
      items: [
        { title: "Lexicons", icon: "lexicon", to: at(corePaths.lexicons()) },
        ...(slots.hide?.includes("spaces") ? [] : [{ title: "Spaces", icon: "spaces", to: at(corePaths.spaces()), needs: "spaces:read" } as const]),
        { title: "Scripts", icon: "code", to: at(corePaths.scripts()), needs: "scripts:read", badge: slots.badges?.scripts },
        { title: "Jobs", icon: "play", to: at(corePaths.jobs()) },
      ],
    },
    {
      id: "integrations",
      label: "Integrations",
      collapsible: true,
      items: [
        { title: "Lexicon Publishing", icon: "publish", to: at(corePaths.publishing()), needs: "lexicons:read" },
        // The section's root, so each of its tabs keeps API lit; /api opens Clients.
        { title: "API", icon: "plug", to: at("/api") },
        { title: "Labelers", icon: "tag", to: at(corePaths.labelers()), needs: "labelers:read" },
        { title: "Plugins", icon: "puzzle", to: at(corePaths.plugins()), needs: "plugins:read", badge: slots.badges?.plugins },
        { title: "Service Identity", icon: "fingerprint", to: at(corePaths.serviceIdentity()), needs: "settings:manage" },
        { title: "Linked Repos", icon: "chain", to: at(corePaths.linkedRepos()), needs: "linked-repos:read" },
      ],
    },
    {
      id: "metrics",
      label: "Metrics",
      collapsible: true,
      items: [
        ...(slots.metrics ?? []),
        { title: "Analytics", icon: "chart", to: at(corePaths.analytics()) },
        { title: "Observability", icon: "logs", to: at(corePaths.observability()) },
      ],
    },
    {
      id: "settings",
      label: "Settings",
      collapsible: true,
      // General: instance settings and feature flags. Team: who may administer the instance.
      items: placeSettings(
        [
          { id: "general", item: { title: "General", icon: "sliders", to: at(corePaths.general()), needs: "settings:manage" } },
          { id: "team", item: { title: "Team", icon: "people", to: at(corePaths.team()), needs: "users:read" } },
        ],
        slots.settings,
      ),
    },
  ];
}

/**
 * Which item is current: the longest `to` the path sits on or under, so a
 * lexicon's tabs keep Lexicons lit.
 */
export function currentItem(groups: ShellNavGroup[], path: string): string | undefined {
  let best: string | undefined;
  for (const group of groups) {
    for (const item of group.items) {
      if (!item.to) continue;
      if ((path === item.to || path.startsWith(`${item.to}/`)) && (!best || item.to.length > best.length)) best = item.to;
    }
  }
  return best;
}

/** Insert host groups after a core group, or at the end. */
export function withGroups(core: ShellNavGroup[], extra: ShellNavGroup[], after?: string): ShellNavGroup[] {
  if (!after) return [...core, ...extra];
  const index = core.findIndex((group) => group.id === after);
  if (index === -1) return [...core, ...extra];
  return [...core.slice(0, index + 1), ...extra, ...core.slice(index + 1)];
}
