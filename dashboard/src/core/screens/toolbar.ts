/** The shown main region; a hidden copy of the page can come first. */
export const mainRegion = () => [...document.querySelectorAll<HTMLElement>("#hv-main")].find((main) => !main.closest("[hidden]")) ?? null;

/**
 * Where focus goes after a confirm removes what opened it: the page's first
 * shown toolbar control, or the main region.
 */
export function focusToolbar(): HTMLElement | null {
  const controls = document.querySelectorAll<HTMLElement>("#hv-main :is(.hv-toolbar, .hv-page-header-actions) :is(button, a):not([disabled])");
  return [...controls].find((control) => !control.closest("[hidden]")) ?? mainRegion();
}
