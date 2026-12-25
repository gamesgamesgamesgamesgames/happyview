import { test, expect } from "./fixtures";
import { toastWith } from "./screen";

test.describe("telemetry settings", () => {
  test.beforeEach(async ({ page, api }) => {
    // One database for the whole run, so each test starts from the same settings.
    await api.put("/admin/settings/telemetry", {
      data: { mode: "off", contact: "", lexicon_names: false, lexicon_structure: false, lexicon_documents: false },
    });
    await page.goto("/dashboard/telemetry");
    await expect(page.getByRole("heading", { name: "Telemetry" })).toBeVisible();
  });

  test("defaults to off with the lexicon toggles disabled", async ({ page }) => {
    await expect(page.getByRole("radio", { name: "Don't send anything" })).toBeChecked();
    await expect(page.getByRole("switch", { name: "Lexicon names" })).toBeDisabled();
  });

  test("shows the exact payload before anything is enabled", async ({ page }) => {
    const report = page.getByLabel("The report");
    await expect(report).toContainText("schema_version");
    await expect(report).toContainText("totals");
  });

  test("the preview omits lexicon names until the toggle is on", async ({ page }) => {
    const report = page.getByLabel("The report");
    await expect(report).toContainText("schema_version");
    await expect(report).not.toContainText('"names"');

    await page.getByRole("radio", { name: "Review each report before sending" }).check();
    await page.getByRole("switch", { name: "Lexicon names" }).click();
    await expect(report).toContainText('"names"');
  });

  test("manual mode reveals the send button", async ({ page }) => {
    const send = page.getByRole("button", { name: "Send and compare" });
    await expect(send).toHaveCount(0);

    await page.getByRole("radio", { name: "Review each report before sending" }).check();
    await expect(send).toBeVisible();
  });

  test("the contact input is disabled while mode is off", async ({ page }) => {
    await expect(page.getByRole("textbox", { name: "Contact" })).toBeDisabled();
  });

  test("a contact value persists across a reload", async ({ page }) => {
    await page.getByRole("radio", { name: "Review each report before sending" }).check();
    const contact = page.getByRole("textbox", { name: "Contact" });
    await expect(contact).toBeEnabled();
    await contact.fill("ops@example.com");

    const saved = page.waitForResponse((res) => res.url().includes("/admin/settings/telemetry") && res.request().method() === "PUT");
    await contact.blur();
    await saved;

    await page.reload();
    await expect(page.getByRole("textbox", { name: "Contact" })).toHaveValue("ops@example.com");
  });

  test("a send with no reachable collector reports a failure, not a silent no-op", async ({ page }) => {
    await page.getByRole("radio", { name: "Review each report before sending" }).check();
    await page.getByRole("button", { name: "Send and compare" }).click();
    await expect(toastWith(page, /Couldn't reach the telemetry collector|Not enough comparable instances/)).toBeVisible({ timeout: 20_000 });
  });
});
