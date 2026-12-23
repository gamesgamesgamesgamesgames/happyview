import type { AdminApi, IdentitySetupStatus } from "../../data/api";
import { h } from "../../dom/h";
import { didWebFor } from "./didWebChecks";
import type { HostCheck } from "./rules";

export type Host = NonNullable<IdentitySetupStatus["didWeb"]>["hosts"][number];

/**
 * Each domain checked once by the instance (hv#623: the domain must reach
 * it), in parallel; a domain that doesn't can't be chosen. `run` checks a
 * new list, `retry` one domain again.
 */
export function hostChecks(api: AdminApi, changed: () => void, signal: AbortSignal) {
  let checks: Record<string, HostCheck> = {};
  let round = 0;
  const check = (host: string, mine = round) => {
    checks = { ...checks, [host]: { state: "checking" } };
    const settle = (result: HostCheck) => {
      if (signal.aborted || mine !== round) return;
      checks = { ...checks, [host]: result };
      changed();
    };
    api.identitySetup.checkDidWebHost(host).then(
      (result) => settle(result.ok ? { state: "ok" } : { state: "failed", reason: result.reason }),
      (cause: unknown) =>
        settle({
          state: "failed",
          reason: cause instanceof Error ? cause.message : "Couldn't check it.",
        }),
    );
  };
  return {
    get: () => checks,
    run(hosts: string[]) {
      round += 1;
      checks = {};
      for (const host of hosts) check(host);
    },
    retry(host: string) {
      check(host);
      changed();
    },
    stop() {
      round += 1;
      checks = {};
    },
  };
}

/**
 * Choosing the domain a did:web uses (Trezy, Dec 3: for launch). Each
 * domain shows whether it reaches the instance; the note says what the
 * choice ties the identity to.
 */
export function hostPicker({
  hosts,
  checks,
  value,
  current,
  onChange,
  onRetry,
}: {
  hosts: Host[];
  checks: Record<string, HostCheck>;
  value: string | null;
  /** The domain it uses now, if any: shown, and not chosen again. */
  current?: string | null;
  onChange: (host: string) => void;
  /** Checks one domain again, after a failure (review, Dec 3). */
  onRetry?: (host: string) => void;
}): HTMLElement {
  if (hosts.length === 0) return h("p", { class: "hv-field-error" }, "This instance has no domain a did:web can use.");
  return h(
    "div",
    { class: "hv-stack" },
    h(
      "fieldset",
      { class: "hv-choice-set" },
      h("legend", { class: "hv-section-title" }, "domain"),
      hosts.map((host) => {
        const check = checks[host.host] ?? { state: "checking" };
        const id = `did-web-host-${host.host.replace(/[^a-z0-9]/gi, "-")}`;
        return h(
          "div",
          { class: "hv-choice" },
          h("input", {
            type: "radio",
            id,
            name: "did-web-host",
            "aria-describedby": `${id}-about`,
            checked: value === host.host,
            disabled: check.state !== "ok" || host.host === current,
            "data-keep": id,
            onchange: () => onChange(host.host),
          }),
          h(
            "span",
            { class: "hv-choice-text" },
            h("label", { for: id, class: "hv-setting-label" }, host.host, host.host === current ? " (current)" : host.primary ? " (primary)" : ""),
            h(
              "span",
              {
                id: `${id}-about`,
                "aria-live": "polite",
                class: check.state === "failed" ? "hv-sub hv-danger-text" : "hv-sub",
              },
              check.state === "checking"
                ? "Checking it reaches this instance…"
                : check.state === "failed"
                  ? [
                      check.reason,
                      onRetry && [
                        " ",
                        h(
                          "button",
                          {
                            type: "button",
                            class: "hv-link-button",
                            "data-keep": `${id}-retry`,
                            onclick: () => onRetry(host.host),
                          },
                          "Check again",
                        ),
                      ],
                    ]
                  : h("span", { class: "hv-mono hv-break" }, didWebFor(host.host)),
            ),
          ),
        );
      }),
    ),
    h(
      "p",
      { class: "hv-sub" },
      "The identity is tied to this domain. If the domain stops pointing at this instance, its DID document stops being served and apps can't reach the instance through it.",
    ),
  );
}
