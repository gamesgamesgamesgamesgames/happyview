import { badge, stacked } from "../../dom/bits";
import { emptyState, fact, h, redraw, skeleton } from "../../dom/h";
import { currentCursor, firstPage, nextPage, pageIndex, pager, previousPage, type Paging } from "../../dom/pager";
import { failed, resource, type Resource } from "../../dom/resource";
import { corePaths } from "../../routes";
import { onInstance } from "../../shell/instanceFrame";
import type { SpacePage } from "../../data/types";

const SPACE_PAGE = 25;

/** Data › Spaces: every space on the instance, newest first (GET /admin/spaces), a page at a time. */
onInstance("[data-screen=spaces]", (root, { api, basePath }, signal) => {
  const slot = root.querySelector<HTMLElement>("[data-slot=list]")!;
  let paging: Paging = firstPage();
  let page: Resource<SpacePage>;
  const load = () => {
    const cursor = currentCursor(paging);
    page = resource(() => api.listSpaces({ cursor, limit: SPACE_PAGE }), draw, signal);
    draw();
  };

  function draw(): void {
    const state = page.get();
    if (state.status === "loading") return redraw(slot, skeleton("Loading spaces…"));
    if (state.status === "error") return redraw(slot, failed("spaces", state, page.reload));
    const { spaces, cursor, unavailable } = state.data;
    // Say where it's switched on.
    if (unavailable) {
      return redraw(
        slot,
        emptyState(
          unavailable,
          h("p", null, "Spaces and their inspector are switched on in ", h("a", { href: `${basePath}${corePaths.general("feature-flags")}` }, "General › Additional Features"), "."),
        ),
      );
    }
    if (spaces.length === 0) return redraw(slot, emptyState("No spaces yet"));
    redraw(slot, [
      h(
        "ul",
        { class: "hv-rows", "data-wide": "grid", "aria-label": "Spaces" },
        spaces.map((space) =>
          h(
            "li",
            null,
            h(
              "article",
              { class: "hv-row" },
              h(
                "div",
                { class: "hv-row-main" },
                h(
                  "div",
                  { class: "hv-row-head" },
                  h(
                    "h2",
                    { class: "hv-row-title" },
                    h("a", { class: "hv-row-link", href: `${basePath}${corePaths.space(space.id)}` }, space.name ?? space.key),
                    h("span", { class: "hv-row-kicker hv-mono" }, space.uri),
                  ),
                  badge(space.type),
                ),
                h("dl", { class: "hv-facts" }, fact("created by", space.creatorDid), fact("created at", stacked(space.createdAt)), fact("updated at", stacked(space.updatedAt))),
              ),
              h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→"),
            ),
          ),
        ),
      ),
      pager({
        label: "Space pages",
        index: pageIndex(paging),
        pageSize: SPACE_PAGE,
        shown: spaces.length,
        hasNext: Boolean(cursor),
        onPrevious: () => ((paging = previousPage(paging)), load()),
        onNext: () => cursor && ((paging = nextPage(paging, cursor)), load()),
      }),
    ]);
  }
  load();
});
