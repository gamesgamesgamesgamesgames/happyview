import { test, expect } from "./fixtures";

const NSID = "test.e2e.lexicondelete.item";
const LEXICON = {
  lexicon: 1,
  id: NSID,
  defs: {
    main: {
      type: "record",
      key: "tid",
      record: { type: "object", properties: { title: { type: "string" } } },
    },
  },
};

test.describe("Lexicon delete", () => {
  test.beforeEach(async ({ api }) => {
    const resp = await api.post("/admin/lexicons", { data: { lexicon_json: LEXICON, backfill: false } });
    if (!resp.ok() && !(await resp.text()).includes("already exists")) throw new Error(`Failed to seed lexicon: ${resp.status()}`);
  });

  test.afterEach(async ({ api }) => {
    await api.delete(`/admin/lexicons/${NSID}`);
  });

  test("delete asks first, and the list no longer has it", async ({ page }) => {
    await page.goto(`/dashboard/lexicons/${NSID}`);
    const dialog = page.getByRole("dialog", { name: `Delete ${NSID}?` });
    const open = async () => {
      await page.getByRole("button", { name: "Actions" }).click();
      await page.getByRole("menuitem", { name: "Delete lexicon" }).click();
      await expect(dialog).toBeVisible();
    };

    await open();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();
    await expect(page).toHaveURL(new RegExp(`/dashboard/lexicons/${NSID}$`));

    await open();
    await dialog.getByRole("button", { name: "Delete lexicon" }).click();
    await expect(page).toHaveURL(/\/dashboard\/lexicons$/);
    await expect(page.getByRole("link", { name: NSID })).toHaveCount(0);
  });
});
