import { test, expect, type Page } from "./fixtures";
import { fact } from "./screen";

// The stack runs no project, so the API's answer for a project-owned entry is
// stubbed: locked when the file is on the instance's own disk, editable when it
// came in a deploy.

const SCRIPT_ID = "xrpc.query:test.e2e.project.thing";
const SCRIPT_PATH = "src/lexicons/test/e2e/project/thing.lua";
const LEXICON_ID = "test.e2e.project.thing";
const LEXICON_PATH = "src/lexicons/test/e2e/project/thing.json";

const projectScript = {
  id: SCRIPT_ID,
  script_type: "lua",
  body: "function handle(input, ctx)\n  return {}\nend\n",
  description: null,
  outbound_xrpcs: null,
  created_at: null,
  updated_at: null,
  recreatable: true,
  needs_migration: [],
  runnable: true,
  layer: "project",
  path: SCRIPT_PATH,
  shadows_stored: true,
  locked: true,
  edited_since_deploy: null,
};

const projectLexicon = {
  id: LEXICON_ID,
  revision: 0,
  lexicon_type: "query",
  backfill: false,
  source: "project",
  layer: "project",
  path: LEXICON_PATH,
  shadows_stored: true,
  authority_did: null,
  last_fetched_at: null,
  created_at: null,
  updated_at: null,
  token_cost: null,
  locked: true,
  edited_since_deploy: null,
  lexicon_json: { lexicon: 1, id: LEXICON_ID, defs: { main: { type: "query", output: { encoding: "application/json" } } } },
};

async function stubScript(page: Page, script: object) {
  await page.route(
    (url) => url.pathname.endsWith(`/admin/scripts/${encodeURIComponent(SCRIPT_ID)}`),
    (route) => (route.request().method() === "GET" ? route.fulfill({ json: script }) : route.fallback()),
  );
}

async function stubLexicon(page: Page, lexicon: object) {
  await page.route(
    (url) => url.pathname.endsWith(`/admin/lexicons/${LEXICON_ID}`),
    (route) => (route.request().method() === "GET" ? route.fulfill({ json: lexicon }) : route.fallback()),
  );
  await page.route(
    (url) => url.pathname.endsWith("/admin/scripts") && url.searchParams.has("suffix"),
    (route) => route.fulfill({ json: [] }),
  );
}

const scriptPage = `/dashboard/scripts/${encodeURIComponent(SCRIPT_ID)}`;

test.describe("Project-owned entries", () => {
  test("a project script on disk is read-only and names its file", async ({ page }) => {
    await stubScript(page, projectScript);
    await page.goto(scriptPage);
    const main = page.getByRole("main");
    await expect(fact(main, "Source")).toHaveText(SCRIPT_PATH);
    await expect(main.getByRole("note").filter({ hasText: "A version saved on this instance is kept, and runs again if the file is removed." })).toBeVisible();
    await expect(main.getByRole("link", { name: "Edit script" })).toBeHidden();
    await expect(main.getByRole("button", { name: "Delete script" })).toBeHidden();
  });

  test("the scripts list marks a project script", async ({ page }) => {
    await page.route(
      (url) => url.pathname.endsWith("/admin/scripts") && !url.searchParams.has("suffix"),
      (route) => (route.request().method() === "GET" ? route.fulfill({ json: [projectScript] }) : route.fallback()),
    );
    await page.goto("/dashboard/scripts");
    const row = page.getByRole("list", { name: "Scripts" }).getByRole("listitem").filter({ hasText: LEXICON_ID });
    await expect(row).toBeVisible();
    await expect(row.getByText("project file", { exact: true })).toBeVisible();
  });

  test("a project lexicon on disk is read-only and names its file", async ({ page }) => {
    await stubLexicon(page, projectLexicon);
    await page.goto(`/dashboard/lexicons/${LEXICON_ID}`);
    const main = page.getByRole("main");
    await expect(fact(main, "source")).toContainText(LEXICON_PATH);
    await expect(fact(main, "source")).toContainText("a stored copy answers again if this file is removed");
    await expect(main.getByRole("button", { name: "Actions" })).toBeHidden();

    await main.getByRole("link", { name: "JSON", exact: true }).click();
    await expect(main.getByText(`Defined in ${LEXICON_PATH} on the instance's own disk. Change it there.`)).toBeVisible();
    await expect(main.getByLabel("Lexicon JSON")).toContainText("application/json");
    await expect(main.locator(".monaco-editor")).toHaveCount(0);

    await main.getByRole("link", { name: "Settings", exact: true }).click();
    await expect(main.getByText(`Defined in ${LEXICON_PATH} on the instance's own disk. Change its indexing and token cost there.`)).toBeVisible();
    await expect(main.getByLabel("Token cost")).toBeDisabled();
  });

  test("a deployed project lexicon is editable and marked when edited", async ({ page }) => {
    await stubLexicon(page, { ...projectLexicon, locked: false, edited_since_deploy: { at: "2026-11-29T12:00:00Z", by: "did:plc:editor" } });
    await page.goto(`/dashboard/lexicons/${LEXICON_ID}`);
    const main = page.getByRole("main");
    await expect(fact(main, "source")).toContainText(LEXICON_PATH);
    await expect(main.getByText("edited since deploy", { exact: true })).toBeVisible();
    await expect(main.getByRole("note").filter({ hasText: "Changed here since the last deploy" })).toBeVisible();
    await main.getByRole("button", { name: "Actions" }).click();
    await expect(page.getByRole("menuitem", { name: "Delete lexicon" })).toBeVisible();
    await page.keyboard.press("Escape");

    await main.getByRole("link", { name: "JSON", exact: true }).click();
    await expect(main.locator(".monaco-editor")).toBeVisible({ timeout: 15_000 });

    await main.getByRole("link", { name: "Settings", exact: true }).click();
    await expect(main.getByLabel("Token cost")).toBeEnabled();
  });

  test("a deployed project script is editable", async ({ page }) => {
    await stubScript(page, { ...projectScript, locked: false });
    await page.goto(scriptPage);
    const main = page.getByRole("main");
    await expect(fact(main, "Source")).toHaveText(SCRIPT_PATH);
    await expect(main.getByRole("link", { name: "Edit script" })).toBeVisible();
    await expect(main.getByRole("button", { name: "Delete script" })).toBeVisible();
  });
});
