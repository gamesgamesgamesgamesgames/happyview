import { test, expect, type Page } from "./fixtures";

const TEXT = "Help shape HappyView.";

const prompt = (page: Page) => page.getByRole("region", { name: "Telemetry" }).filter({ hasText: TEXT });

/**
 * There's no way to un-answer the question, so the consent read is stubbed
 * and each case runs on its own; the dismissal write still reaches the server.
 */
async function withPrompted(page: Page, prompted: boolean) {
  await page.route(
    (url) => url.pathname === "/admin/settings/telemetry",
    async (route) => {
      if (route.request().method() !== "GET") return route.fallback();
      const res = await route.fetch();
      await route.fulfill({ json: { ...(await res.json()), prompted } });
    },
  );
}

const dismissal = (page: Page) => page.waitForResponse((res) => res.url().includes("/admin/settings/telemetry/dismiss") && res.request().method() === "POST");

test.describe("telemetry prompt", () => {
  test("asks an instance that has never been asked, and says what's left out", async ({ page }) => {
    await withPrompted(page, false);
    await page.goto("/dashboard/");
    await expect(prompt(page)).toBeVisible();
    await expect(prompt(page)).toContainText("No records, handles, or DIDs are ever included.");
  });

  test("stays quiet once the question has been answered", async ({ page }) => {
    await withPrompted(page, true);
    const read = page.waitForResponse((res) => new URL(res.url()).pathname === "/admin/settings/telemetry" && res.request().method() === "GET");
    await page.goto("/dashboard/");
    await read;
    await page.waitForLoadState("networkidle");
    await expect(page.getByText(TEXT)).toHaveCount(0);
  });

  test("Review records the answer and opens the telemetry page", async ({ page }) => {
    await withPrompted(page, false);
    await page.goto("/dashboard/");
    const dismissed = dismissal(page);
    await prompt(page).getByRole("button", { name: "Review" }).click();
    expect((await dismissed).ok()).toBe(true);
    await expect(page).toHaveURL(/\/dashboard\/telemetry$/);
    await expect(page.getByRole("heading", { name: "Telemetry" })).toBeVisible();
  });

  test("Not now records the answer, so it isn't asked again", async ({ page }) => {
    await withPrompted(page, false);
    await page.goto("/dashboard/");
    const dismissed = dismissal(page);
    await prompt(page).getByRole("button", { name: "Not now" }).click();
    expect((await dismissed).ok()).toBe(true);
    await expect(page.getByText(TEXT)).toHaveCount(0);
  });
});
