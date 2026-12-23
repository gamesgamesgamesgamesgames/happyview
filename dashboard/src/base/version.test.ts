import { expect, test } from "bun:test";
test("identity modes turn on per project from 3.0.0-beta.40 (Trezy, Dec 3)", async () => {
  const { atLeast, IDENTITY_MODES_SINCE } = await import("./version");
  expect(atLeast("3.0.0-beta.40", IDENTITY_MODES_SINCE)).toBe(true);
  expect(atLeast("3.0.0-beta.38", IDENTITY_MODES_SINCE)).toBe(false);
  expect(atLeast("2.17.13", IDENTITY_MODES_SINCE)).toBe(false);
});

test("identity modes: the releases either side of the gate (review, Dec 3)", async () => {
  const { atLeast, IDENTITY_MODES_SINCE } = await import("./version");
  expect(atLeast("3.0.0-beta.39", IDENTITY_MODES_SINCE)).toBe(false);
  expect(atLeast("3.0.0-beta.41", IDENTITY_MODES_SINCE)).toBe(true);
  expect(atLeast("3.0.0", IDENTITY_MODES_SINCE)).toBe(true);
});

test("a project whose record holds a build SHA reads the version the instance reports (Trezy, Dec 3 round 3)", async () => {
  const { atLeast, runningVersion, RULE_EDITS_SINCE } = await import("./version");
  expect(runningVersion("3.0.0-beta.38", "3.0.0-beta.40")).toBe("3.0.0-beta.38");
  expect(runningVersion("c9de3098", "3.0.0-beta.40")).toBe("3.0.0-beta.40");
  expect(runningVersion("c9de3098", null)).toBe("c9de3098");
  // With the reported version, General and Team's edits come back.
  expect(atLeast(runningVersion("c9de3098", "3.0.0-beta.40"), RULE_EDITS_SINCE)).toBe(true);
  expect(atLeast(runningVersion("c9de3098", null), RULE_EDITS_SINCE)).toBe(false);
});

test("an instance's own version is asked once per project, kept only when it's a version, and a failure stays closed (MARVIN, Dec 3)", async () => {
  const { reportedVersion } = await import("./version");
  let asked = 0;
  expect(await reportedVersion("p1", async () => (asked++, "3.0.0-beta.40"))).toBe("3.0.0-beta.40");
  expect(await reportedVersion("p1", async () => (asked++, "3.0.0-beta.41"))).toBe("3.0.0-beta.40");
  expect(asked).toBe(1);
  expect(await reportedVersion("p2", async () => "c9de3098")).toBeNull();
  expect(await reportedVersion("p3", async () => Promise.reject(new Error("down")))).toBeNull();
  expect(await reportedVersion("p3", async () => "3.0.0-beta.40")).toBe("3.0.0-beta.40");
});
