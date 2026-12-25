import { test, expect, type Page } from "./fixtures";
import { toastWith } from "./screen";

const radio = (page: Page, value: string) => page.locator(`input[type='radio'][value='${value}']`);

async function save(page: Page) {
  await page.getByRole("region", { name: "Save proxy settings" }).getByRole("button", { name: "Save" }).click();
  await expect(toastWith(page, "Saved")).toBeVisible();
}

test.describe("XRPC proxy settings", () => {
  test.beforeEach(async ({ page }) => {
    await page.goto("/dashboard/api/xrpc-proxy");
  });

  test("shows the current mode", async ({ page }) => {
    await expect(radio(page, "open")).toBeChecked();
  });

  test("allowlist mode keeps its patterns", async ({ page }) => {
    await radio(page, "allowlist").check();
    const pattern = page.getByRole("textbox", { name: "Pattern 1" });
    await expect(pattern).toBeVisible();
    await pattern.fill("com.example.*");
    await save(page);

    await page.reload();
    await expect(radio(page, "allowlist")).toBeChecked();
    await expect(page.getByRole("textbox", { name: "Pattern 1" })).toHaveValue("com.example.*");
  });

  test("disabled mode is kept", async ({ page }) => {
    await radio(page, "disabled").check();
    await save(page);
    await page.reload();
    await expect(radio(page, "disabled")).toBeChecked();

    // Open again for the tests after this one.
    await radio(page, "open").check();
    await save(page);
  });

  test("routes by authority by default", async ({ page }) => {
    await expect(radio(page, "authority")).toBeChecked();
  });

  test("routing survives a mode change", async ({ page }) => {
    // Routing and mode are independent axes, and the form posts both. If the
    // server treated an omitted `routing` as "reset to default", which it did
    // before `ProxyConfigUpdate`, editing the mode would silently revert an
    // operator's routing choice. This is that regression, end to end.
    await radio(page, "serviceproxy").check();
    await save(page);
    await radio(page, "blocklist").check();
    await save(page);

    await page.reload();
    await expect(radio(page, "serviceproxy")).toBeChecked();
    await expect(radio(page, "blocklist")).toBeChecked();

    // Defaults again for the tests after this one.
    await radio(page, "authority").check();
    await radio(page, "open").check();
    await save(page);
  });
});
