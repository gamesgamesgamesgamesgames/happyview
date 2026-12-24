import { expect, type Locator, type Page } from "@playwright/test";

/** The value of a fact (a `dt`/`dd` pair) inside `scope`. */
export const fact = (scope: Locator, label: string): Locator => scope.locator(".hv-fact").filter({ has: scope.page().locator("dt").getByText(label, { exact: true }) }).locator("dd");

/** A toast with this text. */
export const toastWith = (page: Page, text: string | RegExp): Locator => page.getByRole("region", { name: "Notifications" }).locator(".hv-toast-text").filter({ hasText: text });

/** Picks an item from the page header's Actions menu. */
export async function chooseAction(page: Page, name: string): Promise<void> {
  await page.getByRole("button", { name: "Actions" }).click();
  await page.getByRole("menuitem", { name, exact: true }).click();
}

/** A row in the list named `list`, picked by a link it holds. */
export const rowWithLink = (page: Page, list: string, link: string): Locator =>
  page.getByRole("list", { name: list }).getByRole("listitem").filter({ has: page.getByRole("link", { name: link, exact: true }) });

/** The Lexicons list searched for `search`, in its detailed view, once `first` shows. Returns each lexicon's card. */
export async function lexiconCards(page: Page, search: string, first: string): Promise<(nsid: string) => Locator> {
  await page.goto("/dashboard/lexicons");
  await page.getByRole("searchbox", { name: "Search" }).fill(search);
  const details = page.getByRole("button", { name: "Show details" });
  await expect(details.or(page.getByRole("button", { name: "Hide details" }))).toBeVisible();
  if (await details.isVisible()) await details.click();
  await expect(rowWithLink(page, "Lexicons", first)).toBeVisible();
  return (nsid: string) => rowWithLink(page, "Lexicons", nsid);
}
