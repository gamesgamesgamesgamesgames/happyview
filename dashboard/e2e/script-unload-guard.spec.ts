import { test, expect, type Page } from "./fixtures";

const JOB_TYPE = "test.e2e.unloadguard";
const ID = `job.run:${JOB_TYPE}`;

/**
 * Asks the page whether its `beforeunload` guard is currently armed, without
 * involving a real navigation. A guard that calls `preventDefault()` is what
 * makes Chrome raise the "Leave site? Changes you made may not be saved."
 * prompt, so `defaultPrevented` is the prompt's precondition.
 *
 * Testing it this way rather than through a real navigation is deliberate:
 * Playwright auto-accepts beforeunload prompts, so a navigation-based test
 * would pass whether or not the guard was armed.
 */
async function unloadGuardArmed(page: Page) {
  return page.evaluate(() => {
    const event = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(event);
    return event.defaultPrevented;
  });
}

async function fillNewJobScript(page: Page) {
  await page.locator("#script-trigger-button").click();
  await page.getByRole("menuitemradio", { name: "job.run (Job)" }).click();
  await page.getByRole("textbox", { name: "Job type" }).fill(JOB_TYPE);
}

test.describe("A new script's unload guard", () => {
  test.afterEach(async ({ api }) => {
    await api.delete(`/admin/scripts/${encodeURIComponent(ID)}`);
  });

  test("guards unsaved changes against leaving the page", async ({ page }) => {
    await page.goto("/dashboard/scripts/new");
    await expect(page.locator("#script-trigger-button")).toBeVisible();
    expect(await unloadGuardArmed(page)).toBe(false);
    await fillNewJobScript(page);
    expect(await unloadGuardArmed(page)).toBe(true);
  });

  test("doesn't warn about losing work once it's saved", async ({ page }) => {
    await page.goto("/dashboard/scripts/new");
    await fillNewJobScript(page);
    // Hold the move to the new script's page, so the form is still showing after the save.
    let release!: () => void;
    const held = new Promise<void>((resolve) => (release = resolve));
    const leaving = new Promise<void>((resolve) =>
      page.route(
        (url) => url.pathname.startsWith("/dashboard/") && decodeURIComponent(url.pathname).includes(ID),
        async (route) => {
          resolve();
          await held;
          await route.fallback();
        },
      ),
    );
    const saved = page.waitForResponse((r) => r.url().endsWith("/admin/scripts") && r.request().method() === "POST");
    await page.getByRole("region", { name: "Add the script" }).getByRole("button", { name: "Save" }).click();
    expect((await saved).ok()).toBe(true);
    await leaving;
    await expect.poll(() => unloadGuardArmed(page)).toBe(false);
    release();
    await expect(page).toHaveURL(new RegExp(`/dashboard/scripts/${encodeURIComponent(ID)}$`));
  });
});
