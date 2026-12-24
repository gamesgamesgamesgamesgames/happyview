import { describe, expect, test } from "bun:test";
import { createFixtureAdapter, subjectLike } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import { withDom } from "../../testing/dom";
import { matchesText, NO_PURGE_FORM, purgeFilter, purgeProblem, purgeScope, purgeSubjectProblem, reachesLonger } from "./purge";
import { purgeSection } from "./purgeSection";

withDom();

const SUBJECT = "did:plc:fxdanaaaaaaaaaaaaaaaaaaa";

function recorder(answer: Record<string, unknown>) {
  const calls: { method: string; path: string; query?: string; json?: unknown }[] = [];
  const api = createHappyViewAdapter({
    send: async ({ method, path, query, json }: AdminRequest) => {
      calls.push({ method, path, query: query?.toString() || undefined, json });
      const body = answer[`${method} ${path}`];
      return new Response(JSON.stringify(body), { status: method === "POST" ? 202 : 200 });
    },
    ruleEdits: true,
    extrasTimeoutMs: 50,
  });
  return { api, calls };
}

describe("the subject a purge deletes by", () => {
  test("is a whole DID or AT URI", () => {
    expect(purgeSubjectProblem(SUBJECT)).toBeNull();
    expect(purgeSubjectProblem(`  ${SUBJECT}  `)).toBeNull();
    expect(purgeSubjectProblem("did:web:example.com")).toBeNull();
    expect(purgeSubjectProblem(`at://${SUBJECT}/games.example.game/abc`)).toBeNull();
    expect(purgeSubjectProblem(`at://${SUBJECT}`)).toBeNull();
    expect(purgeSubjectProblem(`at://${SUBJECT}/games.example.game`)).toBeNull();
    expect(purgeSubjectProblem("did:web:sub.example.com:user:alice")).toBeNull();
    expect(purgeSubjectProblem("did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK")).toBeNull();
    expect(purgeSubjectProblem("at://did:web:example.com/games.example.game/abc")).toBeNull();
  });

  test("never cut off: a short subject would match many accounts", () => {
    for (const subject of [
      "at://did:plc:",
      "at://d",
      "at://did",
      "did:plc:a",
      SUBJECT.slice(0, -1),
      `at://${SUBJECT.slice(0, -1)}`,
      `at://${SUBJECT.slice(0, -1)}/games.example.game/abc`,
      `${SUBJECT}a`,
      `at://${SUBJECT}/`,
      `at://${SUBJECT}/games.example`,
      `at://${SUBJECT}/games.example.game/`,
      "did:web:example",
      "did:web:",
      "at://did:web:localhost",
      "did:key:z6Mk",
      "at://example.com/games.example.game/abc",
    ]) {
      expect(purgeSubjectProblem(subject)).toBe("Needs to be a full DID or AT URI.");
    }
  });

  test("blank is any subject, but never a fragment, which would match far more than one account", () => {
    expect(purgeSubjectProblem("")).toBeNull();
    expect(purgeSubjectProblem("   ")).toBeNull();
    expect(purgeSubjectProblem("plc")).not.toBeNull();
    expect(purgeSubjectProblem("did:")).not.toBeNull();
    expect(purgeSubjectProblem("did:plc:")).not.toBeNull();
    expect(purgeSubjectProblem("at://")).not.toBeNull();
    expect(purgeSubjectProblem("games.example.game")).not.toBeNull();
  });

  test("must be exact: no % or _, which HappyView reads as patterns", () => {
    for (const subject of ["at://%", "at://_", "did:plc:%", "_".repeat(24), `did:plc:${"_".repeat(24)}`, `at://${SUBJECT}/%`, `${SUBJECT}%`]) {
      expect(purgeSubjectProblem(subject)).not.toBeNull();
    }
  });

  test("a did:plc can't be part of a longer subject; anything else can", () => {
    expect(reachesLonger(SUBJECT)).toBe(false);
    expect(reachesLonger("did:web:example.co")).toBe(true);
    expect(reachesLonger(`at://${SUBJECT}/games.example.game/abc`)).toBe(true);
  });

  test("its count reads plainly", () => {
    expect(matchesText(0)).toBe("No entries match.");
    expect(matchesText(1)).toBe("1 entry matches.");
    expect(matchesText(12345)).toBe("12,345 entries match.");
  });
});

describe("the purge form", () => {
  test("sends the filters set, the dates as whole local days", () => {
    expect(purgeFilter(NO_PURGE_FORM)).toEqual({});
    const filter = purgeFilter({ subject: ` ${SUBJECT} `, type: " record.skipped ", severity: ["warn", "error"], category: ["record"], from: "2026-07-01", to: "2026-07-31" });
    expect(filter).toEqual({
      subject: SUBJECT,
      eventType: "record.skipped",
      severity: "warn,error",
      category: "record",
      after: new Date(2026, 6, 1).toISOString(),
      before: new Date(2026, 7, 1).toISOString(),
    });
  });

  test("refuses a cut-off subject and dates the wrong way round", () => {
    expect(purgeProblem(NO_PURGE_FORM)).toBeNull();
    expect(purgeProblem({ ...NO_PURGE_FORM, subject: "did:plc:short" })).toBe("Needs to be a full DID or AT URI.");
    expect(purgeProblem({ ...NO_PURGE_FORM, from: "2026-08-01", to: "2026-07-01" })).toBe("The start date is after the end date.");
  });

  test("says what it takes, or that it takes everything", () => {
    expect(purgeScope(NO_PURGE_FORM)).toEqual([]);
    expect(purgeScope({ ...NO_PURGE_FORM, severity: ["info", "warn"], to: "2026-07-31" })).toEqual(["Severity is info or warn", "On or before 2026-07-31"]);
  });
});

describe("HappyView's count and purge", () => {
  test("count sends the filters set, and nothing for everything", async () => {
    const { api, calls } = recorder({ "GET /admin/events/count": { count: 17 } });
    expect(await api.countEvents({ subject: SUBJECT })).toBe(17);
    await api.countEvents({});
    await api.countEvents({ eventType: "record.skipped", severity: "info,warn" });
    expect(calls).toEqual([
      { method: "GET", path: "/admin/events/count", query: `subject=${encodeURIComponent(SUBJECT)}`, json: undefined },
      { method: "GET", path: "/admin/events/count", query: undefined, json: undefined },
      { method: "GET", path: "/admin/events/count", query: "event_type=record.skipped&severity=info%2Cwarn", json: undefined },
    ]);
  });

  test("purge sends the filters set and answers the job", async () => {
    const { api, calls } = recorder({ "POST /admin/events/purge": { job_id: "job-1" } });
    expect(await api.purgeEvents({ subject: SUBJECT, after: "2026-07-01T05:00:00.000Z" })).toEqual({ jobId: "job-1" });
    expect(calls).toEqual([{ method: "POST", path: "/admin/events/purge", query: undefined, json: { subject: SUBJECT, after: "2026-07-01T05:00:00.000Z" } }]);
  });
});

describe("the fixtures", () => {
  test("delete what the count promised, leave the rest, and record a job", async () => {
    const api = createFixtureAdapter();
    const before = await api.countEvents({ subject: SUBJECT });
    expect(before).toBeGreaterThan(0);
    const all = (await api.listEvents({ limit: 1000 })).events.length;
    const { jobId } = await api.purgeEvents({ subject: SUBJECT });
    expect(await api.countEvents({ subject: SUBJECT })).toBe(0);
    expect((await api.listEvents({ limit: 1000 })).events.length).toBe(all - before);
    expect((await api.getJob(jobId)).type).toBe("happyview.purge-event-logs");
  });

  test("purge everything but the protected audit entries when no filter is set", async () => {
    const api = createFixtureAdapter();
    const listed = (await api.listEvents({ limit: 1000 })).events;
    const audit = listed.filter((e) => e.type.startsWith("space."));
    expect(audit.length).toBeGreaterThan(0);
    expect(await api.countEvents({})).toBe(listed.length - audit.length);
    await api.purgeEvents({});
    expect((await api.listEvents({ limit: 1000 })).events).toEqual(audit);
  });
});

describe("the fixtures' subject match, as HappyView's LIKE", () => {
  test("contains, with % and _ as patterns", () => {
    expect(subjectLike(`at://${SUBJECT}/games.example.game/abc`, SUBJECT)).toBe(true);
    expect(subjectLike("did:web:example.com", "did:web:example.co")).toBe(true);
    expect(subjectLike("did:web:example.com", "did:web:other")).toBe(false);
    expect(subjectLike(`at://${SUBJECT}/x/y`, "at://%")).toBe(true);
    expect(subjectLike(`at://${SUBJECT}/x/y`, "at://_")).toBe(true);
    expect(subjectLike(SUBJECT, "did:plc:%")).toBe(true);
    expect(subjectLike(SUBJECT, "_".repeat(24))).toBe(true);
    expect(subjectLike("games.example.game", "did:plc:%")).toBe(false);
    expect(subjectLike(null, "%")).toBe(true);
    expect(subjectLike("a.b", "a(b")).toBe(false);
  });

  test("so a pattern counts far more than one account, which is why the form refuses it", async () => {
    const api = createFixtureAdapter();
    expect(await api.countEvents({ subject: "_" })).toBeGreaterThan(await api.countEvents({ subject: SUBJECT }));
  });
});

describe("the purge section", () => {
  const dialog = () => {
    const d = document.createElement("dialog");
    d.innerHTML = '<h2 class="hv-dialog-title"></h2><div class="hv-sheet-body"><div class="hv-dialog-body"><div data-slot="purge-body"></div></div></div><p data-slot="error" hidden></p><button data-confirm></button>';
    return d;
  };
  const buttons = (section: HTMLElement) => [...section.querySelectorAll("button")];

  test("offers no delete until a count is in, and any edit takes the count away", async () => {
    const section = purgeSection(createFixtureAdapter(), "/projects/cartridge", dialog(), new AbortController().signal);
    expect(section.querySelector(".hv-section-title")!.textContent).toBe("delete event log entries");
    expect(buttons(section).map((b) => [b.textContent, b.disabled])).toEqual([
      ["Check matches", false],
      ["Delete entries", true],
    ]);
    const input = section.querySelector<HTMLInputElement>("#purge-subject")!;
    input.value = "did:plc:short";
    buttons(section)[0]!.click();
    expect(section.querySelector("#purge-subject-error")!.textContent).toBe("Needs to be a full DID or AT URI.");
    expect(input.getAttribute("aria-invalid")).toBe("true");
    input.value = SUBJECT;
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(section.querySelector("#purge-subject-error")).toBeNull();
    buttons(section)[0]!.click();
    for (let i = 0; i < 100 && !section.querySelector("[role=status]"); i++) await new Promise((done) => setTimeout(done, 20));
    expect(section.querySelector("[role=status]")!.textContent).toMatch(/match/);
    input.value = `${SUBJECT}x`;
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(section.querySelector("[role=status]")).toBeNull();
    expect(buttons(section)[1]!.disabled).toBe(true);
  });
});
