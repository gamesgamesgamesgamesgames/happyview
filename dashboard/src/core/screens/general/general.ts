import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { showTab } from "../../ui/tabNav";
import { flagsPanel } from "./flagsPanel";
import { settingsPanel } from "./settingsPanel";

/** Settings › General: instance-wide settings, and the feature flags they switch, each tab its own address. */
onInstance("[data-screen=general]", (root, instance, signal) => {
  const route = resolveCoreRoute(relativePath(instance));
  const tab = route.screen === "general" ? route.tab : null;
  const panel = showTab(root, instance.basePath, tab, tab ? corePaths.general(tab) : "");
  if (!tab || !panel) return;
  if (tab === "settings") settingsPanel(panel, instance, signal);
  else flagsPanel(panel, instance, signal);
});
