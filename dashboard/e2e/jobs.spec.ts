import { randomUUID } from "crypto";
import pg from "pg";
import { test, expect, type Page } from "./fixtures";
import { DB_URL } from "./auth-helper";
import { fact } from "./screen";

const TEST_DID = "did:plc:e2e-test-admin";

async function seedJob(
  status: string,
  jobType = "test.e2e.export",
): Promise<string> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    const id = randomUUID();
    const now = new Date().toISOString();
    await client.query(
      `INSERT INTO happyview_jobs (id, job_type, status, input, progress, created_by, created_at)
       VALUES ($1, $2, $3, $4, $5, $6, $7)`,
      [
        id,
        jobType,
        status,
        JSON.stringify({ source: "e2e-test" }),
        JSON.stringify({}),
        TEST_DID,
        now,
      ],
    );
    return id;
  } finally {
    await client.end();
  }
}

async function seedJobLogs(
  jobId: string,
  logs: Array<{ level: string; message: string }>,
): Promise<void> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    for (const log of logs) {
      const id = randomUUID();
      const now = new Date().toISOString();
      await client.query(
        `INSERT INTO happyview_job_logs (id, job_id, level, message, created_at)
         VALUES ($1, $2, $3, $4, $5)`,
        [id, jobId, log.level, log.message, now],
      );
    }
  } finally {
    await client.end();
  }
}

async function cleanupJobs(): Promise<void> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    await client.query(
      `DELETE FROM happyview_job_logs WHERE job_id IN (
        SELECT id FROM happyview_jobs WHERE created_by = $1
      )`,
      [TEST_DID],
    );
    await client.query("DELETE FROM happyview_jobs WHERE created_by = $1", [
      TEST_DID,
    ]);
  } finally {
    await client.end();
  }
}

/** The Jobs list, searched down to this spec's jobs. */
async function jobsList(page: Page, search = "test.e2e.job.") {
  await page.goto("/dashboard/jobs");
  await page.getByRole("searchbox", { name: "Search" }).fill(search);
  return page.getByRole("list", { name: "Jobs" });
}

/** A job's sheet, opened from its row. */
async function openJob(page: Page, type: string) {
  const list = await jobsList(page, type);
  await list.getByRole("link", { name: type, exact: true }).click();
  const sheet = page.locator("#job-sheet");
  await expect(sheet.getByRole("heading", { name: type, level: 3 })).toBeVisible();
  return sheet;
}

test.describe("Jobs", () => {
  test.afterEach(async () => {
    await cleanupJobs();
  });

  test("a search that matches no job says so", async ({ page }) => {
    await jobsList(page, "test.e2e.none");
    await expect(page.getByRole("heading", { name: "No jobs match" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Show all jobs" })).toBeVisible();
  });

  test("lists seeded jobs", async ({ page }) => {
    await seedJob("pending", "test.e2e.job.alpha");
    await seedJob("running", "test.e2e.job.beta");
    const list = await jobsList(page);
    await expect(list.getByRole("listitem")).toHaveCount(2);
    await expect(list.getByRole("link", { name: "test.e2e.job.alpha", exact: true })).toBeVisible();
    await expect(list.getByRole("link", { name: "test.e2e.job.beta", exact: true })).toBeVisible();
  });

  test("filters jobs by status", async ({ page }) => {
    await seedJob("pending", "test.e2e.job.pending-job");
    await seedJob("completed", "test.e2e.job.completed-job");
    const list = await jobsList(page);
    await expect(list.getByRole("listitem")).toHaveCount(2);
    await page.getByRole("button", { name: "Status: any" }).click();
    await page.getByRole("menuitemradio", { name: "completed", exact: true }).click();
    await expect(list.getByRole("listitem")).toHaveCount(1);
    await expect(list.getByRole("link", { name: "test.e2e.job.completed-job", exact: true })).toBeVisible();
  });

  test("a job opens in a sheet", async ({ page }) => {
    // Not "pending": the job worker would claim it and fail it for having
    // no script, and the failure message repeats the job type.
    const id = await seedJob("completed", "test.e2e.detail");
    const sheet = await openJob(page, "test.e2e.detail");
    await expect(sheet.getByText(id, { exact: true })).toBeVisible();
    await expect(fact(sheet, "status")).toHaveText("completed");
  });

  test("a running job can be cancelled", async ({ page }) => {
    await seedJob("running", "test.e2e.cancel");
    const sheet = await openJob(page, "test.e2e.cancel");
    await sheet.getByRole("button", { name: "Cancel job" }).click();
    const confirm = page.getByRole("dialog", { name: "Cancel this test.e2e.cancel job?" });
    await expect(confirm).toContainText("It stops at its next checkpoint. What it has done so far stays done.");
    await confirm.getByRole("button", { name: "Cancel job" }).click();
    await expect(confirm).toBeHidden();
    await expect(fact(sheet, "status")).not.toHaveText("running");
  });

  test("a running job can be paused", async ({ page }) => {
    await seedJob("running", "test.e2e.pause");
    const sheet = await openJob(page, "test.e2e.pause");
    await expect(sheet.getByRole("button", { name: "Pause", exact: true })).toBeVisible();
  });

  test("a paused job can be resumed", async ({ page }) => {
    await seedJob("paused", "test.e2e.resume");
    const sheet = await openJob(page, "test.e2e.resume");
    await expect(sheet.getByRole("button", { name: "Resume", exact: true })).toBeVisible();
  });

  test("a job's logs show in its sheet", async ({ page }) => {
    const id = await seedJob("completed", "test.e2e.logs");
    await seedJobLogs(id, [
      { level: "info", message: "starting migration" },
      { level: "warn", message: "rate limited on blob upload" },
      { level: "info", message: "migration complete" },
    ]);
    const sheet = await openJob(page, "test.e2e.logs");
    const logs = sheet.getByRole("region", { name: "logs" });
    await expect(logs).toContainText("starting migration");
    await expect(logs).toContainText("rate limited on blob upload");
    await expect(logs).toContainText("migration complete");
    await expect(logs.locator("[data-level=warn]")).toHaveText("WARN");
    await expect(logs.locator("[data-level=info]")).toHaveCount(2);
  });

  test("a failed job shows its error", async ({ page }) => {
    const client = new pg.Client(DB_URL);
    await client.connect();
    try {
      const now = new Date().toISOString();
      await client.query(
        `INSERT INTO happyview_jobs (id, job_type, status, input, progress, error, created_by, created_at, completed_at)
         VALUES ($1, $2, 'failed', $3, $4, $5, $6, $7, $7)`,
        [randomUUID(), "test.e2e.failed", JSON.stringify({}), JSON.stringify({}), "something went wrong", TEST_DID, now],
      );
    } finally {
      await client.end();
    }
    const sheet = await openJob(page, "test.e2e.failed");
    await expect(fact(sheet, "error")).toHaveText("something went wrong");
  });
});
