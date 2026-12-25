import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { showTab } from "../../ui/tabNav";
import { domainsPanel } from "./domainsPanel";
import { identityPanel } from "./identityPanel";
import { keysPanel } from "./keysPanel";

const PANELS = { identity: identityPanel, "oauth-keys": keysPanel, domains: domainsPanel };

/**
 * Integrations › Service Identity (Trezy's architecture): the identity and
 * its DID document, the key the instance signs OAuth client assertions with,
 * and the domains it serves, each with its own OAuth client.
 */
onInstance("[data-screen=service-identity]", (root, instance, signal) => {
  const route = resolveCoreRoute(relativePath(instance));
  const tab = route.screen === "service-identity" ? route.tab : null;
  const panel = showTab(root, instance.basePath, tab, tab ? corePaths.serviceIdentity(tab) : "");
  if (tab && panel) PANELS[tab](panel, root, instance, signal);
});
