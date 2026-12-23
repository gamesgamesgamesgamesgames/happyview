import { resolveCoreRoute, corePaths } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { showTab } from "../../ui/tabNav";
import { deadLettersPanel } from "./deadLetters";
import { envPanel } from "./envPanel";
import { performancePanel } from "./performance";
import { scriptListPanel } from "./scriptList";

const PANELS = { list: scriptListPanel, env: envPanel, "dead-letters": deadLettersPanel, performance: performancePanel };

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
  const tab = route.screen === "scripts" ? route.tab : null;
  const panel = showTab(root, instance.basePath, tab, tab ? corePaths.scriptsTab(tab) : "");
  if (tab && panel) PANELS[tab](panel, root, instance, signal);
});
