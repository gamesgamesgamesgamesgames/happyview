import pg from "pg";
import { test, expect, type APIRequestContext, type Page } from "./fixtures";
import { DB_URL } from "./auth-helper";
import { fact } from "./screen";

const TEST_NSID = "test.e2e.linkedrepos.item";
const TEST_LEXICON = {
  lexicon: 1,
  id: TEST_NSID,
  defs: {
    main: {
      type: "record",
      key: "tid",
      record: {
        type: "object",
        properties: {
          title: { type: "string" },
        },
      },
    },
  },
};

async function seedLexicon(
  request: APIRequestContext,
) {
  const resp = await request.post("/admin/lexicons", {
    data: {
      lexicon_json: TEST_LEXICON,
      backfill: false,
    },
  });
  if (!resp.ok()) {
    const text = await resp.text();
    if (!text.includes("already exists")) {
      throw new Error(`Failed to seed lexicon: ${resp.status()} ${text}`);
    }
  }
}

async function cleanupLexicon(
  request: APIRequestContext,
) {
  await request.delete(`/admin/lexicons/${encodeURIComponent(TEST_NSID)}`);
}

// Defensive cleanup for the linked_repos rows this spec creates. The dashboard
// deletes a grant's session + auth-state rows transactionally when removed
// through the UI, but a test that fails mid-flow could leave one behind —
// so clean up by content (scopes referencing our seeded collection) rather
// than relying on the UI delete step having run.
async function cleanupLinkedRepos(): Promise<void> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    const like = `%${TEST_NSID}%`;
    await client.query(
      `DELETE FROM happyview_linked_repo_auth_state WHERE grant_id IN (
        SELECT id FROM happyview_linked_repos WHERE scopes LIKE $1
      )`,
      [like],
    );
    await client.query(
      `DELETE FROM happyview_linked_repo_sessions WHERE did IN (
        SELECT did FROM happyview_linked_repos WHERE scopes LIKE $1
      )`,
      [like],
    );
    await client.query(
      "DELETE FROM happyview_linked_repos WHERE scopes LIKE $1",
      [like],
    );
  } finally {
    await client.end();
  }
}

const addDialog = (page: Page) => page.getByRole("dialog", { name: "Add a grant" });

async function openAdd(page: Page) {
  await page.goto("/dashboard/linked-repos");
  await page.getByRole("button", { name: "Add grant" }).click();
  const dialog = addDialog(page);
  await expect(dialog).toBeVisible();
  return dialog;
}

const value = (dialog: ReturnType<typeof addDialog>, row: number) => dialog.getByRole("textbox", { name: `Scope ${row} value`, exact: true });

async function choosePrefix(page: Page, row: number, prefix: string) {
  await addDialog(page).getByRole("button", { name: new RegExp(`^Scope ${row} prefix`) }).click();
  await page.getByRole("menuitemradio", { name: prefix, exact: true }).click();
}

test.describe("Linked repos", () => {
  test.beforeEach(async ({ api }) => {
    await seedLexicon(api);
  });

  test.afterEach(async ({ api }) => {
    await cleanupLinkedRepos();
    await cleanupLexicon(api);
  });

  test("shows the empty state with no grants", async ({ page }) => {
    await page.goto("/dashboard/linked-repos");
    await expect(page.getByRole("heading", { name: "No linked repos yet" })).toBeVisible();
  });

  test("an open grant gets an invite link, shows pending, and is deleted", async ({ page }) => {
    const dialog = await openAdd(page);
    // The account is left empty: this is an open grant, which an invite assigns.
    await value(dialog, 1).fill(TEST_NSID);
    await dialog.getByRole("group", { name: "Scope 1 actions" }).getByLabel("create", { exact: true }).check();
    const expectedScope = `repo:${TEST_NSID}?action=create`;
    // `atproto` is mandatory in every AT Protocol authorization request, so the
    // builder always emits it, and the preview must say so rather than the
    // server silently adding a scope the operator never saw.
    await expect(dialog.locator("#repo-scopes-preview")).toHaveText(`atproto ${expectedScope}`);
    await dialog.getByRole("button", { name: "Create invite link" }).click();

    const minted = page.getByRole("dialog", { name: "The invite for the open grant" });
    await expect(minted).toBeVisible();
    await expect(minted.locator(".hv-secret")).toContainText(/\/auth\/linked-repo\/start\?token=/);
    await minted.getByRole("button", { name: "Done" }).click();
    await expect(minted).toBeHidden();

    const row = page.getByRole("list", { name: "Linked repos" }).getByRole("listitem").filter({ hasText: expectedScope });
    await expect(row).toBeVisible();
    await expect(row.locator(".hv-badge")).toHaveText("pending");
    await expect(fact(row, "open invite links")).toHaveText("1");

    await row.getByRole("button", { name: "Open grant", exact: true }).click();
    const sheet = page.getByRole("dialog", { name: "Open grant" });
    await expect(sheet).toBeVisible();
    await expect(fact(sheet, "scopes")).toHaveText(`atproto ${expectedScope}`);
    await sheet.getByText("Invites", { exact: true }).click();
    await expect(sheet.getByRole("list", { name: "Invites for the open grant" }).getByRole("listitem")).toHaveCount(1);
    await sheet.getByRole("button", { name: "Delete the grant for the open grant" }).click();
    const confirm = page.getByRole("dialog", { name: "Delete the grant for the open grant?" });
    await confirm.getByRole("button", { name: "Delete grant" }).click();
    await expect(page.getByRole("heading", { name: "No linked repos yet" })).toBeVisible();
  });

  test("malformed scopes block the grant", async ({ page }) => {
    const dialog = await openAdd(page);
    const create = dialog.getByRole("button", { name: "Create invite link" });
    // Nothing entered: the builder still emits `atproto`, but that alone
    // authorizes nothing, so the grant stays blocked.
    await expect(create).toBeDisabled();

    // "foo" has too few NSID segments: the client validator is a
    // character-for-character port of the server's.
    await value(dialog, 1).fill("foo?action=create");
    await expect(dialog.getByText("foo isn't an NSID.")).toBeVisible();
    await expect(create).toBeDisabled();
    await value(dialog, 1).fill("com");
    await expect(dialog.getByText("com isn't an NSID.")).toBeVisible();
    await expect(create).toBeDisabled();

    // A space scope is checked against the server's grammar.
    await choosePrefix(page, 1, "space");
    await value(dialog, 1).fill("org.atgrp.members?authority=*&action=write");
    await expect(dialog.getByText("write isn't an action.")).toBeVisible();
    await expect(create).toBeDisabled();
    await value(dialog, 1).fill("org.atgrp.members?authority=*&action=read");
    await expect(dialog.locator("[data-row-error='0']")).toBeHidden();
    await expect(create).toBeEnabled();

    // transition:generic is allowed, but warned about: the grant is long-lived
    // and its scopes can't be narrowed later.
    await choosePrefix(page, 1, "transition");
    await value(dialog, 1).fill("generic");
    await expect(dialog.getByRole("note").filter({ hasText: "transition:generic writes to any collection" })).toBeVisible();
    await expect(create).toBeEnabled();
  });

  test("repo actions come from the boxes", async ({ page }) => {
    const dialog = await openAdd(page);
    const create = dialog.getByRole("button", { name: "Create invite link" });
    const preview = dialog.locator("#repo-scopes-preview");
    const actions = dialog.getByRole("group", { name: "Scope 1 actions" });
    await value(dialog, 1).fill(TEST_NSID);
    // A collection with no actions serialises to `repo:<nsid>`, which the
    // server reads as create *and* update *and* delete. The builder refuses to
    // emit that by accident: scopes are immutable, so an over-broad grant made
    // by not choosing can only be fixed by re-linking the repo.
    await expect(dialog.getByText("Pick at least one action.")).toBeVisible();
    await expect(create).toBeDisabled();

    await actions.getByLabel("create", { exact: true }).check();
    await expect(preview).toHaveText(`atproto repo:${TEST_NSID}?action=create`);
    await expect(create).toBeEnabled();

    // Actions serialise in declaration order, not the order they were clicked,
    // so the same access always produces the same string.
    await actions.getByLabel("delete", { exact: true }).check();
    await actions.getByLabel("update", { exact: true }).check();
    await expect(preview).toHaveText(`atproto repo:${TEST_NSID}?action=create&action=update&action=delete`);

    // `update` without `create` can't upsert: flagged on the row that has the
    // problem rather than as a general note nobody reads.
    await actions.getByLabel("create", { exact: true }).uncheck();
    await actions.getByLabel("delete", { exact: true }).uncheck();
    await expect(dialog.locator("[data-row-upsert='0']")).toHaveText("Without create, put_record can't write a new record unless the script passes a swap_cid.");
    await expect(dialog.locator("[data-row-upsert='0']")).toBeVisible();
    await expect(preview).toHaveText(`atproto repo:${TEST_NSID}?action=update`);
    // Still a legitimate grant, just a narrow one: warned about, not blocked.
    await expect(create).toBeEnabled();
  });

  test("a pasted action query moves into the boxes", async ({ page }) => {
    const dialog = await openAdd(page);
    const actions = dialog.getByRole("group", { name: "Scope 1 actions" });
    // Pasting a whole scope keeps working: the query is lifted into the boxes
    // and the field is left holding the collection alone, so there's never a
    // second, invisible copy of the action list.
    await value(dialog, 1).fill(`${TEST_NSID}?action=create&action=update`);
    await expect(value(dialog, 1)).toHaveValue(TEST_NSID);
    await expect(actions.getByLabel("create", { exact: true })).toBeChecked();
    await expect(actions.getByLabel("update", { exact: true })).toBeChecked();
    await expect(actions.getByLabel("delete", { exact: true })).not.toBeChecked();
    await expect(dialog.locator("#repo-scopes-preview")).toHaveText(`atproto repo:${TEST_NSID}?action=create&action=update`);

    // A malformed action list is left in the field so the error can name it,
    // rather than being silently swallowed by the boxes.
    await value(dialog, 1).fill(`${TEST_NSID}?action=frobnicate`);
    await expect(value(dialog, 1)).toHaveValue(`${TEST_NSID}?action=frobnicate`);
    await expect(dialog.getByText("frobnicate isn't an action. Use create, update, or delete.")).toBeVisible();
    await expect(dialog.getByRole("button", { name: "Create invite link" })).toBeDisabled();
  });
});
