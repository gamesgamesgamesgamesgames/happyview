import type { InstanceInfo, UpdateStatus } from "../../../core/data/types";
import { mono, newTab, settingRow, timestamp } from "../../../core/dom/bits";
import { h, type Child } from "../../../core/dom/h";

const NONE = "—";

export function instanceRows(info: InstanceInfo): HTMLElement[] {
  const value = (text: string | null, code = false) => [text ? (code ? mono(text) : text) : NONE];
  return [
    settingRow("Version", value(info.version, true)),
    settingRow("Public URL", value(info.publicUrl, true)),
    settingRow("Database", value(info.database)),
    settingRow("Jetstream", value(info.jetstreamUrl, true)),
    settingRow("Relay", value(info.relayUrl, true)),
    settingRow("PLC directory", value(info.plcUrl, true)),
  ];
}

/** What the update check knows, in a sentence, with its links. */
export function updateLines(status: UpdateStatus): Child {
  const links = (offer: NonNullable<UpdateStatus["available"]>) => [
    offer.releaseUrl && [" ", newTab(offer.releaseUrl, "Release notes")],
    !status.managed && offer.upgradeGuideUrl && [" ", newTab(offer.upgradeGuideUrl, "How to upgrade")],
  ];
  const summary: Child =
    status.state === "available" && status.available
      ? [`${status.available.version} is available on the ${status.available.channel} channel.`, links(status.available)]
      : status.state === "current"
        ? `Up to date on the ${status.channel ?? "current"} channel.`
        : status.state === "disabled"
          ? "Update checks are off (UPDATE_CHECK=off)."
          : status.state === "dev"
            ? "A development build, so there are no updates to check for."
            : status.lastError
              ? "No check has succeeded yet."
              : "Not checked yet.";
  return [
    h("p", null, summary),
    status.otherLine && h("p", null, `HappyView ${status.otherLine.version} is out on the ${status.otherLine.channel} channel.`, links(status.otherLine)),
    status.managed && h("p", { class: "hv-sub" }, "Your hosting provider handles upgrades for this instance."),
    status.lastError && h("p", { class: "hv-sub" }, `The last check failed: ${status.lastError}`),
    status.checkedAt && h("p", { class: "hv-sub" }, "Last checked ", timestamp(status.checkedAt, true), "."),
  ];
}
