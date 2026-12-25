import { test, expect, type Page } from "./fixtures";
import { resetServiceIdentity } from "./auth-helper";
import { skipIdentity } from "./flows";

async function chooseDidWeb(page: Page) {
  await page.goto("/dashboard/setup");
  await page.getByRole("radio", { name: "Use your domain" }).check();
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByRole("heading", { name: "finish setup" })).toBeVisible();
}

test.describe("Setup, the rest", () => {
  test.beforeEach(async () => {
    await resetServiceIdentity();
  });

  // Setup finished again, without an identity, for the projects after this one.
  test.afterAll(async ({ api }) => {
    await resetServiceIdentity();
    await skipIdentity(api);
  });

  test("Skip for now finishes setup without an identity", async ({ page }) => {
    await page.goto("/dashboard/setup");
    await page.getByRole("radio", { name: "Skip for now" }).check();
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("heading", { name: "help shape happyview" })).toBeVisible();
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("heading", { name: "your appview is ready" })).toBeVisible();
    await expect(page.getByText("HappyView is running with its own sign-in.", { exact: false })).toBeVisible();
  });

  test("Choose another mode goes back to the modes, and another can be picked", async ({ page }) => {
    await chooseDidWeb(page);
    await page.getByRole("button", { name: "Choose another mode" }).click();
    await expect(page.getByRole("radio", { name: "Use your domain" })).toBeVisible();
    await page.getByRole("radio", { name: "Create a new network identity" }).check();
    await expect(page.getByRole("button", { name: "Continue" })).toBeEnabled();
  });

  test("a did:web document that can't be read still lets setup finish anyway", async ({ page }) => {
    await page.route("**/admin/service-identity/setup/did-document", (route) => route.fulfill({ status: 500, json: { error: "unavailable" } }));
    await chooseDidWeb(page);
    await expect(page.getByText("The DID document couldn't be read.")).toBeVisible();
    await expect(page.getByRole("button", { name: /^Finish anyway/ })).toBeEnabled();
  });

  test("focus moves to the step on each move", async ({ page }) => {
    await chooseDidWeb(page);
    await expect.poll(() => page.evaluate(() => document.activeElement?.getAttribute("tabindex"))).toBe("-1");
  });
});
