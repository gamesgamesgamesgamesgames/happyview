import { test, expect, type Page } from "./fixtures";

async function replaceLexiconJson(page: Page, text: string) {
  await page.locator(".monaco-editor").first().click();
  await page.keyboard.press("ControlOrMeta+KeyA");
  await page.evaluate((value) => {
    const data = new DataTransfer();
    data.setData("text/plain", value);
    document.activeElement?.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
  }, text);
}

const lexiconWithId = (id: string) =>
  JSON.stringify({
    lexicon: 1,
    id,
    defs: { main: { type: "record", key: "tid", record: { type: "object", required: [], properties: {} } } },
  });

test.describe("Lexicon ID validation", () => {
  test.beforeEach(async ({ page }) => {
    await page.goto("/dashboard/lexicons/new");
    await expect(page.locator(".monaco-editor").first()).toBeVisible();
  });

  const save = (page: Page) => page.getByRole("region", { name: "Save the lexicon JSON" }).getByRole("button", { name: "Save" });

  test("the template carries a valid placeholder NSID", async ({ page }) => {
    await expect(save(page)).toBeEnabled();
  });

  test("Save is unavailable while the ID is empty", async ({ page }) => {
    await replaceLexiconJson(page, lexiconWithId(""));
    await expect(save(page)).toBeDisabled();
    await expect(page.getByText("Must be a valid NSID, such as com.example.getThing.")).toBeVisible();
  });

  test("Save is unavailable while the ID is not an NSID", async ({ page }) => {
    await replaceLexiconJson(page, lexiconWithId("not-an-nsid"));
    await expect(save(page)).toBeDisabled();
  });

  test("Save comes back once the ID is an NSID", async ({ page }) => {
    await replaceLexiconJson(page, lexiconWithId(""));
    await expect(save(page)).toBeDisabled();
    await replaceLexiconJson(page, lexiconWithId("test.e2e.lexiconid.thing"));
    await expect(save(page)).toBeEnabled();
  });
});
