import { host } from "../../dom/host";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { showTab } from "../../ui/tabNav";
import { compressionPanel } from "./compressionPanel";
import { databasePanel } from "./databasePanel";
import { eventsPanel } from "./eventsPanel";
import { carriesEventFilters } from "./health";
import { jetstreamPanel } from "./jetstreamPanel";
import { pipelinePanel } from "./pipelinePanel";

const PANELS = { pipeline: pipelinePanel, events: eventsPanel, database: databasePanel, compression: compressionPanel, jetstream: jetstreamPanel };

/**
 * Metrics › Observability: what's failing (Pipeline), the event log, the
 * database's health and its one-time vacuum, record compression, and the
 * live Jetstream consumer. Tabs under the title, each its own address.
 */
onInstance("[data-screen=observability]", (root, instance, signal) => {
  const route = resolveCoreRoute(relativePath(instance));
  const query = new URLSearchParams(window.location.search);
  // A filtered event-log link from before Pipeline took /observability goes on to the log, filters kept.
  if (route.screen === "observability" && route.tab === "pipeline" && carriesEventFilters(query)) {
    host().navigate(`${instance.basePath}${corePaths.observability("events")}?${query}`, { replace: true });
    return;
  }
  const tab = route.screen === "observability" ? route.tab : null;
  const panel = showTab(root, instance.basePath, tab, tab ? corePaths.observability(tab) : "");
  if (tab && panel) PANELS[tab](panel, instance, signal);
});
