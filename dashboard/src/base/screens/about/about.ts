import { redraw, skeleton } from "../../../core/dom/h";
import { failed, resource } from "../../../core/dom/resource";
import { onInstance } from "../../../core/shell/instanceFrame";
import { instanceRows, updateLines } from "./lines";

onInstance("[data-screen=about]", (root, { api }, signal) => {
  const instanceSlot = root.querySelector<HTMLElement>("[data-slot=instance]")!;
  const updatesSection = root.querySelector<HTMLElement>("[data-slot=updates-section]")!;
  const updatesSlot = root.querySelector<HTMLElement>("[data-slot=updates]")!;
  const info = resource(() => api.getInstanceInfo(), () => draw(), signal);
  // Said only where it can be read: an older server, or an admin without the permission, has no update section.
  const updates = resource(() => api.getUpdateStatus(), () => draw(), signal);

  function draw() {
    const read = info.get();
    redraw(
      instanceSlot,
      read.status === "loading" ? skeleton("Loading the instance…", 6) : read.status === "error" ? failed("the instance", read, info.reload) : instanceRows(read.data),
    );
    const status = updates.get();
    updatesSection.hidden = status.status !== "ready";
    redraw(updatesSlot, status.status === "ready" ? updateLines(status.data) : null);
  }
  draw();
});
