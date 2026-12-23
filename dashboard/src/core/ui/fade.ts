/**
 * Fades a scrolling area's edge where there's more to scroll (Trezy, Dec 2,
 * as Dice UI's Scroller): sets `data-fade` to "start", "end" or "both", which
 * core.css turns into a mask on `.hv-fade`. Nothing to scroll, no fade. It
 * follows the content as it changes (review, Dec 2). Returns what stops it.
 */
export function watchFade(el: HTMLElement): () => void {
  const update = () => {
    const before = el.scrollTop > 1;
    const after = el.scrollTop + el.clientHeight < el.scrollHeight - 1;
    const fade = before && after ? "both" : before ? "start" : after ? "end" : "";
    if (fade) el.dataset.fade = fade;
    else delete el.dataset.fade;
  };
  update();
  el.addEventListener("scroll", update, { passive: true });
  const resized = typeof ResizeObserver === "function" ? new ResizeObserver(update) : null;
  resized?.observe(el);
  const changed = typeof MutationObserver === "function" ? new MutationObserver(update) : null;
  changed?.observe(el, { childList: true, subtree: true });
  return () => {
    el.removeEventListener("scroll", update);
    resized?.disconnect();
    changed?.disconnect();
  };
}
