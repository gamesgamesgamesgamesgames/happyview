import { test, expect, type Page } from "./fixtures";

const JOB_TYPE = "test.e2e.myjob";
const ID = `job.run:${JOB_TYPE}`;

async function newJobScript(page: Page) {
  await page.goto("/dashboard/scripts/new");
  await page.locator("#script-trigger-button").click();
  await page.getByRole("menuitemradio", { name: "job.run (Job)" }).click();
}

const save = (page: Page) => page.getByRole("region", { name: "Add the script" }).getByRole("button", { name: "Save" });

test.describe("A job script", () => {
  test.afterEach(async ({ api }) => {
    await api.delete(`/admin/scripts/${encodeURIComponent(ID)}`);
  });

  test("the Job trigger asks for a job type, not a lexicon", async ({ page }) => {
    await newJobScript(page);
    await expect(page.getByRole("textbox", { name: "Job type" })).toBeVisible();
    await expect(page.locator("#script-lexicon-button")).toBeHidden();
  });

  test("starts from the job template", async ({ page }) => {
    await newJobScript(page);
    await expect(page.getByText("ctx.job.progress").first()).toBeVisible();
  });

  test("is created and opens on its own page", async ({ page }) => {
    await newJobScript(page);
    await page.getByRole("textbox", { name: "Job type" }).fill(JOB_TYPE);
    await save(page).click();
    await expect(page).toHaveURL(new RegExp(`/dashboard/scripts/${encodeURIComponent(ID)}$`));
    await expect(page.getByText(ID, { exact: true })).toBeVisible();
  });

  test("shows in the scripts list", async ({ page, api }) => {
    expect((await api.post("/admin/scripts", { data: { id: ID, body: "function handle()\n  return { ok = true }\nend" } })).ok()).toBe(true);
    await page.goto("/dashboard/scripts");
    await page.getByRole("searchbox", { name: "Search" }).fill(JOB_TYPE);
    const row = page.getByRole("list", { name: "Scripts" }).getByRole("listitem").filter({ hasText: JOB_TYPE });
    await expect(row).toHaveCount(1);
    await expect(row).toContainText("lua");
  });

  test("a reserved job type is refused before saving", async ({ page }) => {
    await newJobScript(page);
    const jobType = page.getByRole("textbox", { name: "Job type" });
    await jobType.fill("instance.operation.test");
    await expect(jobType).toHaveAccessibleDescription(/A final \.test is for test files\./);
    await expect(save(page)).toBeDisabled();
    await jobType.fill("happyview.mine");
    await expect(jobType).toHaveAccessibleDescription(/The happyview\. prefix is for built-in jobs\./);
    await expect(save(page)).toBeDisabled();
  });
});
