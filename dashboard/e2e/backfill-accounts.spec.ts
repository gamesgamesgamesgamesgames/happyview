import { test, expect, type Page } from "./fixtures";
import { createPdsAccount, type Account } from "./session";

async function openStart(page: Page) {
  await page.goto("/dashboard/jobs");
  await page.getByRole("button", { name: "Start backfill" }).click();
  const dialog = page.getByRole("dialog", { name: "Start a backfill" });
  await expect(dialog).toBeVisible();
  return dialog;
}

test.describe("Backfill for specific accounts", () => {
  let alice: Account;
  let bob: Account;

  test.beforeAll(async () => {
    [alice, bob] = await Promise.all([createPdsAccount("alice"), createPdsAccount("bob")]);
  });

  test("starts one job for the accounts typed, one per row", async ({ page }) => {
    const dialog = await openStart(page);
    await dialog.getByRole("textbox", { name: "Account 1" }).fill(alice.did);
    await dialog.getByRole("textbox", { name: "Account 2" }).fill(`@${bob.did}`);
    await expect(dialog.getByRole("textbox", { name: "Account 3" })).toHaveValue("");
    await expect(dialog.getByText("Account backfills always crawl each account's data server.")).toBeVisible();

    const started = page.waitForRequest((r) => r.url().endsWith("/admin/backfill") && r.method() === "POST");
    await dialog.getByRole("button", { name: "Start backfill" }).click();
    expect((await started).postDataJSON().dids).toEqual([alice.did, bob.did]);
    await expect(page).toHaveURL(/\/dashboard\/jobs\/[^/]+$/);
    await expect(page.locator("#job-sheet")).toBeVisible();
  });

  test("a pasted list becomes a row per account, and a repeat is sent once", async ({ page }) => {
    const dialog = await openStart(page);
    const first = dialog.getByRole("textbox", { name: "Account 1" });
    await first.focus();
    await page.evaluate(
      (text) => {
        const data = new DataTransfer();
        data.setData("text", text);
        document.activeElement!.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
      },
      `${alice.did}, ${bob.did}\n${alice.did}`,
    );
    await expect(dialog.getByRole("textbox", { name: "Account 2" })).toHaveValue(bob.did);
    await expect(dialog.getByRole("textbox", { name: "Account 3" })).toHaveValue(alice.did);

    const started = page.waitForRequest((r) => r.url().endsWith("/admin/backfill") && r.method() === "POST");
    await dialog.getByRole("button", { name: "Start backfill" }).click();
    expect((await started).postDataJSON().dids).toEqual([alice.did, bob.did]);
  });
});
