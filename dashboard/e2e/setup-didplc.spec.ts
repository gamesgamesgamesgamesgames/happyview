import { test, expect } from "./fixtures";
import { resetServiceIdentity } from "./auth-helper";
import { skipIdentity } from "./flows";

test.describe("Setup, did:plc", () => {
  test.beforeAll(async () => {
    await resetServiceIdentity();
  });

  // Setup finished again, without an identity, for the projects after this one.
  test.afterAll(async ({ api }) => {
    await resetServiceIdentity();
    await skipIdentity(api);
  });

  test("registering a did:plc, saving its rotation key, and finishing", async ({ page }) => {
    await page.goto("/dashboard/setup");
    await page.getByRole("radio", { name: "Create a new network identity" }).check();
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("heading", { name: "finish setup" })).toBeVisible();

    await page.getByRole("button", { name: "Register the DID" }).click();
    const download = page.getByRole("button", { name: "Download the rotation key" });
    await expect(download).toBeVisible({ timeout: 30000 });
    await expect(page.getByText(/^Registered as did:plc:/)).toBeVisible();

    const finish = page.getByRole("button", { name: "Finish setup" });
    await expect(finish).toBeDisabled();
    await Promise.all([page.waitForEvent("download"), download.click()]);
    await expect(page.getByRole("button", { name: "Download it again" })).toBeVisible();
    await expect(finish).toBeDisabled();
    await page.getByLabel("I've stored the rotation key somewhere safe.").check();
    await expect(finish).toBeEnabled();
    await finish.click();

    await expect(page.getByRole("heading", { name: "help shape happyview" })).toBeVisible();
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("heading", { name: "your appview is ready" })).toBeVisible();
  });
});
