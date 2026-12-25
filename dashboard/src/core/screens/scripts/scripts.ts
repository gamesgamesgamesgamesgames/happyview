import { host } from "../../dom/host";
import { resolveCoreRoute, corePaths } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { gateTabs, showTab } from "../../ui/tabNav";
import { deadLettersPanel } from "./deadLetters";
import { envPanel } from "./envPanel";
import { performancePanel } from "./performance";
import { scriptListPanel } from "./scriptList";

const PANELS = { list: scriptListPanel, env: envPanel, performance: performancePanel };

/**
 * Scripts and its sub-pages (Trezy's architecture): the scripts, their
 * environment variables, the events they failed on, and how they perform,
 * as tabs under the Scripts title. A script's own page shares this one's
 * address shape, so this page steps aside for it (script.ts).
 */
onInstance("[data-screen=scripts]", (root, instance, signal) => {
  const route = resolveCoreRoute(relativePath(instance));
  root.hidden = route.screen === "script";
  if (root.hidden) return;
  const tab = route.screen === "scripts" ? route.tab : route.screen === "dead-letter" ? "dead-letters" : null;
  const panel = showTab(root, instance.basePath, tab, tab ? corePaths.scriptsTab(tab) : "");
  const allowed = gateTabs(
    root.querySelector("[data-tabs]")!,
    {
      [corePaths.scriptsTab("list")]: "scripts:read",
      [corePaths.scriptsTab("env")]: "script-variables:read",
      [corePaths.scriptsTab("dead-letters")]: "dead-letters:read",
      [corePaths.scriptsTab("performance")]: "metrics:read",
    },
    viewing(instance).holds,
  );
  if (allowed) return host().navigate(`${instance.basePath}${allowed}`, { replace: true });
  if (!tab || !panel) return;
  if (tab === "dead-letters") deadLettersPanel(panel, root, instance, route.screen === "dead-letter" ? route.id : null, signal);
  else PANELS[tab](panel, root, instance, signal);
});
