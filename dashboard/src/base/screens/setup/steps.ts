import type { IdentitySetupStatus } from "../../../core/data/api";
import type { TelemetrySettings } from "../../../core/data/types";

export type SetupStep = "identity" | "finish" | "telemetry" | "done";

export const SETUP_STEPS: { key: SetupStep; label: string }[] = [
  { key: "identity", label: "Identity" },
  { key: "finish", label: "Verify" },
  { key: "telemetry", label: "Telemetry" },
  { key: "done", label: "Done" },
];

/** Where setup picks up on a page load: the identity's own step until it's finished, then the telemetry question if nobody has answered it. */
export function resumeAt(status: Pick<IdentitySetupStatus, "mode" | "complete">, telemetry: TelemetrySettings | null): SetupStep | "home" {
  if (status.complete) return telemetry && !telemetry.prompted ? "telemetry" : "home";
  return status.mode ? "finish" : "identity";
}
