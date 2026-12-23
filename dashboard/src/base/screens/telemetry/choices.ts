import type { TelemetryMode } from "../../../core/data/types";
import { h } from "../../../core/dom/h";

export const TELEMETRY_MODES: { value: TelemetryMode; label: string; hint: string }[] = [
  { value: "off", label: "Don't send anything", hint: "No telemetry leaves this instance. This is the default." },
  { value: "manual", label: "Review each report before sending", hint: "Nothing is sent automatically. You read each report and send it yourself." },
  { value: "auto", label: "Send automatically, once a day", hint: "The instance sends each report itself, without a review." },
];

/** The three answers as a radio group; `name` keeps two of them on one page apart. */
export function modeChoices(name: string, mode: TelemetryMode, disabled: boolean, onChoose: (mode: TelemetryMode) => void): HTMLFieldSetElement {
  return h(
    "fieldset",
    { class: "hv-choice-set", disabled },
    h("legend", { class: "hv-visually-hidden" }, "Telemetry"),
    TELEMETRY_MODES.map((m) => {
      const id = `${name}-${m.value}`;
      return h(
        "div",
        { class: "hv-choice" },
        h("input", { type: "radio", id, name, value: m.value, checked: m.value === mode, "aria-describedby": `${id}-hint`, "data-keep": id, onchange: () => onChoose(m.value) }),
        h("span", { class: "hv-choice-text" }, h("label", { for: id, class: "hv-setting-label" }, m.label), h("span", { id: `${id}-hint`, class: "hv-sub" }, m.hint)),
      );
    }),
  );
}
