import { test, expect, type APIRequestContext } from "./fixtures";

const NSID = "test.e2e.scriptdelete.item";
const ID = `record.create:${NSID}`;

async function seedScript(api: APIRequestContext) {
  const lexicon = await api.post("/admin/lexicons", {
    data: { lexicon_json: { lexicon: 1, id: NSID, defs: { main: { type: "record", key: "tid", record: { type: "object", properties: { title: { type: "string" } } } } } }, backfill: false },
  });
  if (!lexicon.ok() && !(await lexicon.text()).includes("already exists")) throw new Error(`Failed to seed lexicon: ${lexicon.status()}`);
  const script = await api.post("/admin/scripts", { data: { id: ID, body: "function handle(record)\n  return record\nend" } });
  if (!script.ok() && !(await script.text()).includes("already exists")) throw new Error(`Failed to seed script: ${script.status()}`);
}

test.describe("Deleting a script", () => {
  test.beforeEach(async ({ api }) => {
    await seedScript(api);
  });

  test.afterEach(async ({ api }) => {
    await api.delete(`/admin/scripts/${encodeURIComponent(ID)}`);
    await api.delete(`/admin/lexicons/${NSID}`);
  });

  test("asks first, says what stops, and leaves the list without it", async ({ page, api }) => {
    await page.goto("/dashboard/scripts");
    await page.getByRole("searchbox", { name: "Search" }).fill(NSID);
    const row = page.getByRole("list", { name: "Scripts" }).getByRole("listitem").filter({ hasText: NSID });
    await row.getByRole("link").click();
    await expect(page).toHaveURL(new RegExp(`/dashboard/scripts/${encodeURIComponent(ID)}$`));

    const remove = page.getByRole("button", { name: "Delete script" });
    const dialog = page.getByRole("dialog", { name: `Delete ${ID}?` });
    await remove.click();
    await expect(dialog).toContainText("Events stop running through it. Records keep indexing as they are.");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();

    await remove.click();
    await dialog.getByRole("button", { name: "Delete script" }).click();
    await expect(page).toHaveURL(/\/dashboard\/scripts\/?$/);
    await expect(page.getByRole("list", { name: "Scripts" }).or(page.getByRole("heading", { name: /^No scripts/ }))).toBeVisible();
    await expect(page.getByRole("list", { name: "Scripts" }).getByRole("listitem").filter({ hasText: NSID })).toHaveCount(0);
    expect((await api.get(`/admin/scripts/${encodeURIComponent(ID)}`)).status()).toBe(404);
  });
});
