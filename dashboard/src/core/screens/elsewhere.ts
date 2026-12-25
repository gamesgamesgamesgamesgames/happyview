import { host } from "../dom/host";
import { corePaths, resolveCoreRoute } from "../routes";
import { onInstance, relativePath } from "../shell/instanceFrame";

onInstance("[data-screen=elsewhere]", (root, instance) => {
  const route = resolveCoreRoute(relativePath(instance));
  root.hidden = route.screen !== "not-found";
  if (route.screen === "redirect") host().navigate(`${instance.basePath}${route.to}`, { replace: true });
  // A host without an Overview of its own opens Lexicons at the root.
  if (route.screen === "overview" && !root.parentElement?.querySelector("[data-screen=overview]")) {
    host().navigate(`${instance.basePath}${corePaths.lexicons()}`, { replace: true });
  }
});
