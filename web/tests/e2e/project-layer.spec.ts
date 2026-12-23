import { test, expect } from "@playwright/test";
import { loginAsTestAdmin } from "./auth-helper";

// The e2e stack runs no project, so the API's answer for a project-owned entry
// is supplied here. What this pins is how the dashboard renders an entry the
// API says a file owns: locked when that file is on the instance's own disk,
// editable when it came in a deploy.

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
  lexicon_json: {
    lexicon: 1,
    id: LEXICON_ID,
    defs: { main: { type: "query", output: { encoding: "application/json" } } },
  },
};

test.describe("Project-owned entries", () => {
  test.beforeEach(async ({ page }) => {
    await loginAsTestAdmin(page);
  });

  test("a project script on disk renders read-only with its file path", async ({
    page,
  }) => {
    await page.route(
      (url) =>
        url.pathname.endsWith(
          `/admin/scripts/${encodeURIComponent(SCRIPT_ID)}`,
        ),
      async (route) => {
        if (route.request().method() !== "GET") return route.continue();
        await route.fulfill({ json: projectScript });
      },
    );

    await page.goto(
      `/dashboard/settings/scripts/${encodeURIComponent(SCRIPT_ID)}`,
    );

    const footer = page.locator("footer");
    await expect(footer.getByText(SCRIPT_PATH)).toBeVisible({ timeout: 5000 });
    await expect(footer.getByRole("button", { name: /^save/i })).toHaveCount(0);
    await expect(
      footer.getByRole("button", { name: /delete script/i }),
    ).toHaveCount(0);
    await expect(page.locator("#description")).toHaveAttribute("readonly", "");
    await expect(
      page.getByText(/dashboard version of this script is kept/i),
    ).toBeVisible();
  });

  test("the scripts list offers no delete for a project script on disk", async ({
    page,
  }) => {
    await page.route(
      (url) =>
        url.pathname.endsWith("/admin/scripts") &&
        !url.searchParams.has("suffix"),
      async (route) => {
        if (route.request().method() !== "GET") return route.continue();
        await route.fulfill({ json: [projectScript] });
      },
    );

    await page.goto("/dashboard/settings/scripts");

    const row = page.locator("table tbody tr", {
      hasText: "test.e2e.project.thing",
    });
    await expect(row).toBeVisible({ timeout: 5000 });
    await expect(row.getByText("Project file")).toBeVisible();
    await expect(
      row.getByRole("button", { name: /delete script/i }),
    ).toHaveCount(0);
  });

  test("a project lexicon on disk renders read-only with its file path", async ({
    page,
  }) => {
    await page.route(
      (url) => url.pathname.endsWith(`/admin/lexicons/${LEXICON_ID}`),
      async (route) => {
        if (route.request().method() !== "GET") return route.continue();
        await route.fulfill({ json: projectLexicon });
      },
    );
    await page.route(
      (url) =>
        url.pathname.endsWith("/admin/scripts") &&
        url.searchParams.has("suffix"),
      (route) => route.fulfill({ json: [] }),
    );

    await page.goto(`/dashboard/lexicons/${LEXICON_ID}`);

    const footer = page.locator("footer");
    await expect(footer.getByText(LEXICON_PATH)).toBeVisible({ timeout: 5000 });
    await expect(footer.getByRole("button", { name: /^save/i })).toHaveCount(0);
    await expect(
      footer.getByRole("button", { name: /delete lexicon/i }),
    ).toHaveCount(0);
    await expect(page.locator("#token-cost")).toBeDisabled();
    await expect(
      page.getByText(/stored version of this lexicon is kept/i),
    ).toBeVisible();
    // The JSON editor is read-only: typing into it must not change it.
    const editor = page.locator(".monaco-editor").first();
    await expect(editor).toBeVisible({ timeout: 10000 });
    const lines = editor.locator(".view-lines");
    await expect(lines).toContainText("application/json");
    await lines.click();
    await page.keyboard.type("zzz");
    await expect(lines).not.toContainText("zzz");
  });

  test("the lexicons list offers no delete for a project lexicon on disk", async ({
    page,
  }) => {
    await page.route(
      (url) => url.pathname.endsWith("/admin/lexicons"),
      async (route) => {
        if (route.request().method() !== "GET") return route.continue();
        await route.fulfill({ json: [projectLexicon] });
      },
    );

    await page.goto("/dashboard/lexicons");

    const row = page.locator("table tbody tr", { hasText: LEXICON_ID });
    await expect(row).toBeVisible({ timeout: 5000 });
    await expect(row.getByRole("button", { name: /delete/i })).toHaveCount(0);
  });

  test("the lexicons list filters to project lexicons", async ({ page }) => {
    const manualLexicon = {
      ...projectLexicon,
      id: "test.e2e.manual.thing",
      source: "manual",
      layer: "manual",
      path: null,
      shadows_stored: false,
    };
    await page.route(
      (url) => url.pathname.endsWith("/admin/lexicons"),
      async (route) => {
        if (route.request().method() !== "GET") return route.continue();
        await route.fulfill({ json: [projectLexicon, manualLexicon] });
      },
    );

    await page.goto("/dashboard/lexicons");

    const projectRow = page.locator("table tbody tr", { hasText: LEXICON_ID });
    const manualRow = page.locator("table tbody tr", {
      hasText: manualLexicon.id,
    });
    await expect(manualRow).toBeVisible({ timeout: 5000 });

    await page
      .getByRole("toolbar")
      .getByRole("button", { name: "Source" })
      .click();
    await page.getByRole("option", { name: /^project/i }).click();

    await expect(projectRow).toBeVisible();
    await expect(manualRow).toHaveCount(0);
  });

  test("a deployed project lexicon is editable and marked when edited", async ({
    page,
  }) => {
    const deployed = {
      ...projectLexicon,
      locked: false,
      edited_since_deploy: {
        at: "2026-11-29T12:00:00Z",
        by: "did:plc:editor",
      },
    };
    await page.route(
      (url) => url.pathname.endsWith(`/admin/lexicons/${LEXICON_ID}`),
      async (route) => {
        if (route.request().method() !== "GET") return route.continue();
        await route.fulfill({ json: deployed });
      },
    );
    await page.route(
      (url) =>
        url.pathname.endsWith("/admin/scripts") &&
        url.searchParams.has("suffix"),
      (route) => route.fulfill({ json: [] }),
    );

    await page.goto(`/dashboard/lexicons/${LEXICON_ID}`);

    await expect(page.getByText(LEXICON_PATH)).toBeVisible({ timeout: 5000 });
    await expect(page.getByText("Edited since deploy")).toBeVisible();
    const footer = page.locator("footer");
    await expect(footer.getByRole("button", { name: /^save/i })).toBeVisible();
    await expect(
      footer.getByRole("button", { name: /delete lexicon/i }),
    ).toBeVisible();
    await expect(page.locator("#token-cost")).toBeEnabled();
  });

  test("a deployed project script is editable", async ({ page }) => {
    const deployed = { ...projectScript, locked: false };
    await page.route(
      (url) =>
        url.pathname.endsWith(
          `/admin/scripts/${encodeURIComponent(SCRIPT_ID)}`,
        ),
      async (route) => {
        if (route.request().method() !== "GET") return route.continue();
        await route.fulfill({ json: deployed });
      },
    );

    await page.goto(
      `/dashboard/settings/scripts/${encodeURIComponent(SCRIPT_ID)}`,
    );

    await expect(page.getByText(SCRIPT_PATH)).toBeVisible({ timeout: 5000 });
    await expect(
      page.locator("footer").getByRole("button", { name: /delete script/i }),
    ).toBeVisible();
    await expect(page.locator("#description")).not.toHaveAttribute(
      "readonly",
      "",
    );
  });
});
