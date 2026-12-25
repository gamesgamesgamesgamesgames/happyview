import { test, expect, type Page } from "./fixtures";
import { rowWithLink } from "./screen";

// A dynamic route is built once, as a `_` shell, so a link to a real id is a
// path the build never wrote. The router has to swap to that shell's page in
// place; a value on `window` survives that and is gone after a full load.

const NSID = "test.e2e.navigation.item";
const LEXICON = { lexicon: 1, id: NSID, defs: { main: { type: "record", key: "tid", record: { type: "object", properties: { title: { type: "string" } } } } } };

const mark = (page: Page) => page.evaluate(() => ((window as { noReload?: boolean }).noReload = true));
const stillTheSamePage = (page: Page) => page.evaluate(() => (window as { noReload?: boolean }).noReload === true);

test.describe("Dynamic route navigation", () => {
  test("opening an installed plugin doesn't reload the page", async ({ page }) => {
    await page.goto("/dashboard/plugins");
    const link = rowWithLink(page, "Installed plugins", "Lua").getByRole("link", { name: "Lua", exact: true });
    await expect(link).toBeVisible();
    await mark(page);
    await link.click();
    await expect(page).toHaveURL(/\/dashboard\/plugins\/happyview-lua$/);
    await expect(page.getByRole("heading", { level: 1 })).toContainText("Lua");
    expect(await stillTheSamePage(page)).toBe(true);
  });

  test("opening a lexicon doesn't reload the page", async ({ page, api }) => {
    const resp = await api.post("/admin/lexicons", { data: { lexicon_json: LEXICON, backfill: false } });
    if (!resp.ok() && !(await resp.text()).includes("already exists")) throw new Error(`Failed to seed lexicon: ${resp.status()}`);
    try {
      await page.goto("/dashboard/lexicons");
      await page.getByRole("searchbox", { name: "Search" }).fill(NSID);
      const link = rowWithLink(page, "Lexicons", NSID).getByRole("link", { name: NSID, exact: true });
      await expect(link).toBeVisible();
      await mark(page);
      await link.click();
      await expect(page).toHaveURL(new RegExp(`/dashboard/lexicons/${NSID.replace(/\./g, "\\.")}$`));
      await expect(page.getByRole("main").getByText(NSID).first()).toBeVisible();
      expect(await stillTheSamePage(page)).toBe(true);
    } finally {
      await api.delete(`/admin/lexicons/${NSID}`);
    }
  });
});
