import { test, expect, type Page } from "./fixtures";
import { fact } from "./screen";

/**
 * A compiled module's handler comes from a project build, which this stack
 * does not have, so the row is served from a route stub. What is under test
 * is the rendering: a module row is read-only and says which module, path,
 * function and build it is.
 */
const ID = "xrpc.query:app.test.echo";
const ROW = {
  id: ID,
  script_type: "rust",
  body: "",
  description: null,
  outbound_xrpcs: null,
  created_at: null,
  updated_at: null,
  recreatable: true,
  needs_migration: [],
  runnable: true,
  layer: "project",
  path: "modules/registry",
  shadows_stored: false,
  locked: true,
  edited_since_deploy: null,
  module: {
    module: "registry",
    path: "modules/registry",
    handler: "echo",
    hash: "9f2c1e7d4b8a3f60c5e2d1b0a9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6",
  },
};

async function serve(page: Page, row: typeof ROW) {
  await page.route(
    (url) => url.pathname.endsWith(`/admin/scripts/${encodeURIComponent(ID)}`),
    (route) => (route.request().isNavigationRequest() ? route.continue() : route.fulfill({ json: row })),
  );
}

test.describe("A compiled module's handler", () => {
  test("is read-only and says which module, crate, function, and build it is", async ({ page }) => {
    await serve(page, ROW);
    await page.goto(`/dashboard/scripts/${encodeURIComponent(ID)}`);
    const main = page.locator("main");
    await expect(main.getByRole("note")).toContainText("A compiled module answers this trigger.");
    await expect(fact(main, "Module")).toHaveText("registry");
    await expect(fact(main, "Crate")).toHaveText("modules/registry");
    await expect(fact(main, "Handler")).toHaveText("echo");
    await expect(fact(main, "Build")).toHaveText(ROW.module.hash);
    await expect(page.getByRole("link", { name: "Edit script" })).toBeHidden();
    await expect(page.getByRole("button", { name: "Delete script" })).toBeHidden();
    await expect(page.getByText(/No interpreter is installed/)).toHaveCount(0);
  });

  test("leaves out a function the build didn't record", async ({ page }) => {
    await serve(page, { ...ROW, module: { ...ROW.module, handler: "" } });
    await page.goto(`/dashboard/scripts/${encodeURIComponent(ID)}`);
    const main = page.locator("main");
    await expect(fact(main, "Module")).toHaveText("registry");
    await expect(main.getByText("Handler", { exact: true })).toHaveCount(0);
  });
});
