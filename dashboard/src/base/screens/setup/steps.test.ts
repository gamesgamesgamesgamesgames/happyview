import { expect, test } from "bun:test";
import type { TelemetrySettings } from "../../../core/data/types";
import { resumeAt } from "./steps";

const telemetry = (prompted: boolean): TelemetrySettings => ({
  mode: "off",
  contact: null,
  lexiconNames: false,
  lexiconStructure: false,
  lexiconDocuments: false,
  collectorUrl: "https://telemetry.example",
  prompted,
  managed: false,
});

test("setup picks up where it was left", () => {
  expect(resumeAt({ mode: null, complete: false }, telemetry(false))).toBe("identity");
  expect(resumeAt({ mode: "did_plc", complete: false }, telemetry(false))).toBe("finish");
  expect(resumeAt({ mode: "did_web", complete: true }, telemetry(false))).toBe("telemetry");
  expect(resumeAt({ mode: "did_web", complete: true }, telemetry(true))).toBe("home");
});

test("without the telemetry settings, a finished setup is done", () => {
  expect(resumeAt({ mode: "not_exposed", complete: true }, null)).toBe("home");
});
