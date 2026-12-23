import { host } from "../dom/host";
import { resolveCoreRoute } from "../routes";
import { onInstance, relativePath } from "../shell/instanceFrame";

onInstance("[data-screen=elsewhere]", (root, instance) => {
  const route = resolveCoreRoute(relativePath(instance));
  root.hidden = route.screen !== "not-found";
  if (route.screen === "redirect") host().navigate(`${instance.basePath}${route.to}`, { replace: true });
});
