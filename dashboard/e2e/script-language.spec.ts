import { test, expect } from "./fixtures";

test.describe("Script language", () => {
  test("the installed languages are what the API lists", async ({ api }) => {
    const resp = await api.get("/admin/scripts/languages");
    expect(resp.ok()).toBe(true);
    expect(await resp.json()).toEqual(["lua"]);
  });

  test("with one language installed, it's the only one offered", async ({ page }) => {
    await page.goto("/dashboard/scripts/new");
    const language = page.locator("#script-language-button");
    await expect(language).toHaveText(/lua/);
    await language.click();
    await expect(page.getByRole("menuitemradio")).toHaveCount(1);
    await expect(page.getByRole("menuitemradio", { name: "lua" })).toBeVisible();
  });
});
