import { test, expect } from "@playwright/test";
import { createPdsAccount, makeUser, signedInContext, BASE_URL, routeIdentity } from "./session";

test.describe("Setup gate", () => {
  test("a signed-out visitor gets the sign-in screen", async ({ browser }) => {
    const context = await browser.newContext({ baseURL: BASE_URL, ignoreHTTPSErrors: true });
    await routeIdentity(context);
    const page = await context.newPage();
    await page.goto("/dashboard/lexicons");
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible({ timeout: 30_000 });
    await expect(page.locator("#hv-handle")).toBeVisible();
    await context.close();
  });

  test("a signed-in admin is sent to setup until the identity is set up, from any page", async ({ browser }) => {
    const account = await createPdsAccount("gate");
    await makeUser(account.did);
    const context = await signedInContext(browser, account);
    const page = await context.newPage();
    for (const path of ["/dashboard/", "/dashboard/service-identity"]) {
      await page.goto(path);
      await expect(page).toHaveURL(/\/dashboard\/setup$/, { timeout: 30_000 });
      await expect(page.getByRole("heading", { name: "Welcome to HappyView" })).toBeVisible();
    }
    await context.close();
  });
});
