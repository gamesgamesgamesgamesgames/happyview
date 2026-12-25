import { test, expect } from "./fixtures";
import { resetServiceIdentity } from "./auth-helper";

test.describe("Setup", () => {
  test.beforeAll(async () => {
    await resetServiceIdentity();
  });

  test("the did:web flow finishes, picking up at the same step after a reload", async ({ page }) => {
    await page.goto("/dashboard/setup");
    await page.getByRole("radio", { name: "Use your domain" }).check();
    await page.getByRole("button", { name: "Continue" }).click();

    const finish = page.getByRole("heading", { name: "finish setup" });
    await expect(finish).toBeVisible();
    await page.reload();
    await expect(finish).toBeVisible({ timeout: 15_000 });

    await page.getByRole("button", { name: /^Finish (setup|anyway)/ }).click();
    await expect(page.getByRole("heading", { name: "help shape happyview" })).toBeVisible();
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("heading", { name: "your appview is ready" })).toBeVisible();
  });

  test("the telemetry question defaults to off and moves on", async ({ page }) => {
    await resetServiceIdentity();
    await page.goto("/dashboard/setup");
    await page.getByRole("radio", { name: "Use your domain" }).check();
    await page.getByRole("button", { name: "Continue" }).click();
    await page.getByRole("button", { name: /^Finish (setup|anyway)/ }).click();

    await expect(page.getByRole("heading", { name: "help shape happyview" })).toBeVisible();
    await expect(page.getByRole("radio", { name: "Don't send anything" })).toBeChecked();
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("heading", { name: "help shape happyview" })).toHaveCount(0);
    await expect(page.getByRole("heading", { name: "your appview is ready" })).toBeVisible();
  });

  test("setup sends a finished instance on to the dashboard", async ({ page }) => {
    await page.goto("/dashboard/setup");
    await expect(page).toHaveURL(/\/dashboard\/lexicons$/, { timeout: 15_000 });
  });
});
