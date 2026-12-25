import { h } from "../../core/dom/h";
import { branding, type Branding } from "../reach";

/** The instance's logo, named for it, or HappyView's wordmark when it has none. */
export const brandMark = ({ appName, logoUrl }: Branding): Node => (logoUrl ? h("img", { class: "hv-brand-logo", src: logoUrl, alt: appName ?? "HappyView" }) : document.createTextNode("HappyView"));

/** Draws the brand into every `[data-brand]` under `root`. */
export function drawBrand(root: ParentNode = document): void {
  for (const slot of root.querySelectorAll<HTMLElement>("[data-brand]")) slot.replaceChildren(brandMark(branding.get()));
}

/** The tab title's product name: the instance's own name when it has one. */
export const productName = (): string => branding.get().appName ?? "HappyView";
