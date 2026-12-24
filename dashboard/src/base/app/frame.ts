import { clearKept } from "../../core/dom/resource";
import { drawCrumbs, drawNav } from "../../core/shell/draw";
import { coreNav } from "../../core/shell/nav";
import { coreTrail, documentTitle, type Crumb } from "../../core/shell/trail";
import { at, ROOT, within } from "../root";
import { branding } from "../reach";
import { drawAccountMenu } from "./accountMenu";
import { drawBrand, productName } from "./brand";
import { session } from "./auth";
import { disconnect, instance } from "./instance";
import { navBadges } from "./notices";

/** HappyView's own pages, beside core's: under Settings, after Team. */
export const BASE_PAGES: Record<string, { title: string; icon: "monitor" | "info"; needs?: string }> = {
  "/telemetry": { title: "Telemetry", icon: "monitor", needs: "settings:manage" },
  "/about": { title: "About", icon: "info" },
};

export const baseTrail = (path: string): Crumb[] => (BASE_PAGES[path] ? [{ label: BASE_PAGES[path].title }] : coreTrail(path, ROOT));

const part = (name: string) => document.querySelector<HTMLElement>(`[data-shell=${name}]`);

const signOut = () => {
  const state = session.state.get();
  if (state.status !== "signed-in") return;
  clearKept();
  disconnect();
  void session.signOut(state.session);
};

/** The HappyView dashboard's parts of the shell (BaseApp.astro): the nav, the breadcrumb and tab title, and the account menu, drawn once the instance is connected and again after each page swap. */
function draw() {
  drawBrand();
  const current = instance.get();
  if (!current) {
    document.title = productName();
    for (const el of document.querySelectorAll<HTMLElement>("[data-shell]")) {
      el.replaceChildren();
      delete el.dataset.shape;
    }
    return;
  }
  const path = window.location.pathname;
  const nav = part("nav");
  const settings = Object.entries(BASE_PAGES).map(([to, page]) => ({ ...page, to: at(to) }));
  if (nav) drawNav(nav, coreNav(ROOT, { overview: ROOT || "/", hide: current.spaceInspector === false ? ["spaces"] : [], settings, badges: navBadges.get() }), path);
  const trail = baseTrail(within(path));
  const crumbs = part("crumbs");
  if (crumbs) drawCrumbs(crumbs, trail);
  document.title = documentTitle(trail, productName());
  const account = part("account");
  if (account) drawAccountMenu(account, { label: "Account", onSignOut: current.viewerDid ? signOut : undefined });
}

instance.subscribe(draw);
branding.subscribe(draw);
navBadges.subscribe(draw);
document.addEventListener("astro:after-swap", draw);
document.addEventListener("astro:page-load", draw);
draw();
