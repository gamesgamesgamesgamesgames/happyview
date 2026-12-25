import { onPage } from "../../core/dom/lifecycle";
import { h, redraw } from "../../core/dom/h";
import { linkResult, RESULTS } from "./invite";

onPage(() => {
  const column = document.querySelector<HTMLElement>("[data-link=result] .hv-gate-column");
  if (!column) return;
  const { status, handle } = linkResult(window.location.search);
  const copy = RESULTS[status];
  redraw(column, [
    h("div", null, h("h1", { class: "hv-gate-title" }, copy.title), h("p", { class: "hv-gate-purpose" }, copy.text(handle))),
    copy.note && h("p", { class: "hv-gate-note" }, copy.note),
  ]);
});
