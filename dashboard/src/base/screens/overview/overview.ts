import { redraw, skeleton, h } from "../../../core/dom/h";
import { failed, resource } from "../../../core/dom/resource";
import { resolveCoreRoute } from "../../../core/routes";
import { onInstance, relativePath } from "../../../core/shell/instanceFrame";
import { viewing } from "../../../core/shell/viewer";
import { overviewBody } from "./view";

onInstance("[data-screen=overview]", (root, instance, signal) => {
  root.hidden = resolveCoreRoute(relativePath(instance)).screen !== "overview";
  if (root.hidden) return;
  const body = root.querySelector<HTMLElement>("[data-slot=body]")!;
  if (!viewing(instance).holds("stats:read")) {
    redraw(body, h("p", { class: "hv-notice", role: "note" }, "Record counts need the stats:read permission."));
    return;
  }
  const totals = resource(() => instance.api.getTotals(), draw, signal);
  function draw() {
    const read = totals.get();
    redraw(body, read.status === "loading" ? skeleton("Loading the record counts…", 4) : read.status === "error" ? failed("the record counts", read, totals.reload) : overviewBody(read.data));
  }
  draw();
});
