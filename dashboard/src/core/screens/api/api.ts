import { host } from "../../dom/host";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { showTab } from "../../ui/tabNav";
import { clientsPanel } from "../apiClients/clientsPanel";
import { apiKeysPanel } from "./apiKeysPanel";
import { proxyPanel } from "./proxyPanel";

const PANELS = { clients: clientsPanel, keys: apiKeysPanel, "xrpc-proxy": proxyPanel };

/**
 * API (Trezy's architecture): the apps that call this instance (Clients),
 * the admin API keys (Keys), and which unknown methods it forwards (XRPC
 * Proxy). Tabs under the title, each its own address.
 */
onInstance("[data-screen=api]", (root, instance, signal) => {
  const route = resolveCoreRoute(relativePath(instance));
  if (route.screen === "redirect") {
    root.hidden = true;
    host().navigate(`${instance.basePath}${route.to}`, { replace: true });
    return;
  }
  const tab = route.screen === "api" ? route.tab : null;
  const panel = showTab(root, instance.basePath, tab, tab ? corePaths.api(tab) : "");
  if (tab && panel) PANELS[tab](panel, root, instance, signal);
});
