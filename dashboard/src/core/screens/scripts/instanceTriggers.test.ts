import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import { composeScriptId, isScriptTrigger, jobTypeProblem, REPO_EVENTS, scriptTarget, suffixProblem } from "../../data/handlers";
import { toInstalled, type WirePlugin } from "../../data/plugins";
import { deleteEffect, scriptTitle } from "./rules";
import { hookChoices, TRIGGER_OPTIONS } from "./rules";

const values = TRIGGER_OPTIONS.flatMap((o) => ("value" in o ? [o.value] : []));

describe("triggers no lexicon owns (HappyView's identity, account, repo, job, and hook triggers)", () => {
  test("the Trigger menu offers each repo event, a job, and a plugin hook after the lexicon triggers", () => {
    expect(values).toEqual([
      "record.index",
      "record.create",
      "record.update",
      "record.delete",
      "labeler.apply",
      "xrpc.query",
      "xrpc.procedure",
      "identity:update",
      "account:update",
      "account:activate",
      "account:deactivate",
      "account:suspend",
      "account:delete",
      "repo:sync",
      "job.run",
      "hook",
    ]);
    expect(TRIGGER_OPTIONS.filter((o) => "separator" in o)).toHaveLength(2);
    expect(values.every(isScriptTrigger)).toBe(true);
    expect(isScriptTrigger("account:explode")).toBe(false);
  });

  test("a repo event's id is the trigger alone; a job's and a hook's carry their suffix", () => {
    for (const { trigger } of REPO_EVENTS) expect(composeScriptId(trigger, "")).toBe(trigger);
    expect(composeScriptId("job.run", "export")).toBe("job.run:export");
    expect(composeScriptId("hook", "webhook-relay/before_send")).toBe("hook:webhook-relay/before_send");
    expect(composeScriptId("record.create", "com.example.post")).toBe("record.create:com.example.post");
  });

  test("a script id reads back as what it names", () => {
    expect(scriptTarget("account:delete")).toEqual({ kind: "event", trigger: "account:delete", label: "Account deleted" });
    expect(scriptTarget("job.run:export")).toEqual({ kind: "job", type: "export" });
    expect(scriptTarget("hook:webhook-relay/before_send")).toEqual({ kind: "hook", hook: "webhook-relay/before_send" });
    expect(scriptTarget("xrpc.query:com.example.get")).toEqual({ kind: "lexicon", trigger: "xrpc.query", nsid: "com.example.get" });
    expect(scriptTarget("account:explode")).toEqual({ kind: "other" });
    expect(scriptTarget("")).toEqual({ kind: "other" });
  });

  test("a job type follows HappyView's grammar", () => {
    expect(jobTypeProblem("export")).toBeNull();
    expect(jobTypeProblem("nightly.export_v2-a")).toBeNull();
    expect(jobTypeProblem("")).toBe("Enter a job type.");
    expect(jobTypeProblem("a".repeat(129))).toBe("Keep it to 128 characters.");
    expect(jobTypeProblem("Export")).toContain("Lowercase");
    expect(jobTypeProblem("-export")).toContain("Lowercase");
    expect(jobTypeProblem("happyview.backfill")).toContain("built-in");
    expect(jobTypeProblem("nightly.test")).toContain("test files");
  });

  test("what each trigger still needs before a new script has an id", () => {
    expect(suffixProblem("account:delete", "")).toBeNull();
    expect(suffixProblem("job.run", "")).toBe("Enter a job type.");
    expect(suffixProblem("job.run", "export")).toBeNull();
    expect(suffixProblem("hook", "")).toBe("Pick a plugin hook.");
    expect(suffixProblem("hook", "webhook-relay/before_send")).toBeNull();
    expect(suffixProblem("record.create", "")).toBe("Pick a lexicon.");
  });

  test("hooks come from what installed plugins declare", async () => {
    const { plugins } = await createFixtureAdapter({ latencyMs: 0 }).listPlugins();
    expect(hookChoices(plugins)).toEqual([
      { suffix: "webhook-relay/before_send", description: "Change a payload, or drop it, before it goes to the webhook." },
      { suffix: "webhook-relay/on_failure", description: null },
    ]);
    const wire: WirePlugin = { id: "p", name: "P", version: "1.0.0", plugin_type: "library" };
    expect(toInstalled(wire).hooks).toEqual([]);
    expect(toInstalled({ ...wire, hooks: [{ name: "check" }] }).hooks).toEqual([{ name: "check", description: null }]);
  });

  test("a script's title and what deleting it does, by what it names", () => {
    expect(scriptTitle("account:suspend", scriptTarget("account:suspend"))).toBe("Account suspended or taken down");
    expect(scriptTitle("job.run:export", scriptTarget("job.run:export"))).toBe("Job: export");
    expect(scriptTitle("hook:p/check", scriptTarget("hook:p/check"))).toBe("Plugin hook: p/check");
    expect(scriptTitle("record.create:com.example.post", scriptTarget("record.create:com.example.post"))).toBe("Post: Create");
    expect(deleteEffect(scriptTarget("job.run:export"))).toBe("Jobs of this type fail until a script handles them again.");
    expect(deleteEffect(scriptTarget("xrpc.query:com.example.get"))).toContain("endpoint");
    expect(deleteEffect(scriptTarget("repo:sync"))).toBe("Events stop running through it.");
  });

  test("the fixture instance saves and lists them like any other script", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    await api.saveScript({ id: "identity:update", language: "lua", body: "function handle() end" });
    const ids = (await api.listScripts()).map((s) => s.id);
    expect(ids).toContain("identity:update");
    expect(ids).toContain("account:delete");
    expect(ids).toContain("job.run:export");
  });
});
