import { openDialog } from "@happyview/design-system/behaviors";
import type { OrphanedPublication, PublishingRule, PublishTarget } from "../../data/types";
import { badge } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { fieldMessage, identity, switchRow } from "../../dom/controls";
import { button, emptyState, fact, h, redraw, type Child } from "../../dom/h";
import { pending, resource } from "../../dom/resource";
import { corePaths } from "../../routes";
import { onInstance } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { memberNames } from "../../ui/memberName";
import { focusToolbar } from "../toolbar";
import { coverageOf, coverageText, patternProblem, targetKey, targetName } from "./rules";

/**
 * Integrations › Lexicon Publishing: the rules that decide which account
 * publishes each lexicon (the most specific match wins). Add a rule, change
 * where it publishes and whether it publishes on its own, or delete it. A
 * rule's pattern can't change: delete it and add another. Changing a rule
 * is a PATCH, so it waits on the release that allows one. Records left
 * published for deleted lexicons are listed to unpublish.
 */
onInstance("[data-screen=publishing]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const publishes = viewing(instance).holds("lexicons:publish");
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const add = $<HTMLButtonElement>("[data-action=add]");
  const failure = $<HTMLElement>("[data-slot=failure]");
  const slot = $<HTMLElement>("[data-slot=rules]");
  const adding = $<HTMLDialogElement>("#rule-add");
  const editingDialog = $<HTMLDialogElement>("#rule-edit");
  const deletingDialog = $<HTMLDialogElement>("#rule-delete");
  const unpublishing = $<HTMLDialogElement>("#publish-unpublish");
  const patternField = adding.querySelector<HTMLElement>("[data-field=pattern]")!;
  const patternInput = patternField.querySelector("input")!;
  const editable = api.capabilities.patchRequests && publishes;
  let target = "instance";
  let auto = false;
  let busy: string | null = null;
  let editing: PublishingRule | null = null;
  let deleting: PublishingRule | null = null;
  let orphan: OrphanedPublication | null = null;

  const rules = resource(() => api.listPublishingRules(), () => draw(), signal);
  const targets = resource(() => api.listPublishTargets(), () => draw(), signal);
  const lexicons = resource(() => api.listLexicons(), () => drawPattern(), signal);
  const orphans = resource(() => api.listOrphanedPublications(), () => draw(), signal);
  const nameOf = memberNames(api, signal);

  const available = (): PublishTarget[] => {
    const state = targets.get();
    return state.status === "ready" ? state.data : [];
  };
  const chosen = () => available().find((t, i) => targetKey(t, i) === target);
  const ruleInput = () => {
    const pick = chosen();
    return {
      targetKind: (pick?.kind === "linked_repo" ? "linked_repo" : "instance") as "instance" | "linked_repo",
      linkedRepoId: pick?.kind === "linked_repo" ? pick.linkedRepoId : null,
    };
  };
  const needsSetup = () => targets.get().status === "ready" && !available().some((t) => t.available);

  const destinations = () =>
    h(
      "fieldset",
      { class: "hv-fieldset" },
      h("legend", { class: "hv-setting-label" }, "Publishes to"),
      h(
        "div",
        { class: "hv-radios hv-radios--stack" },
        available().map((t, i) => {
          const hidden = t.kind !== "instance" && !t.linkedRepoId;
          const key = targetKey(t, i);
          return h(
            "label",
            null,
            h("input", { type: "radio", name: "rule-target", checked: target === key, disabled: !t.available || hidden, onchange: () => (target = key) }),
            targetName(t),
            hidden
              ? h("span", { class: "hv-sub" }, " (choosing a linked repo needs the linked-repos:read permission)")
              : !t.available
                ? h("span", { class: "hv-sub" }, ` (${t.reason ?? "unavailable"})`)
                : !t.canUnpublish && h("span", { class: "hv-sub" }, " (its grant can't delete, so unpublishing won't work)"),
          );
        }),
      ),
    );

  const toggle = async (rule: PublishingRule, autoPublish: boolean) => {
    busy = rule.id;
    failure.hidden = true;
    draw();
    try {
      await api.updatePublishingRule(rule.id, { autoPublish });
      rules.reload();
    } catch (cause) {
      failure.textContent = cause instanceof Error ? cause.message : "That didn't save. Try again.";
      failure.hidden = false;
    } finally {
      busy = null;
      draw();
    }
  };

  const row = (rule: PublishingRule) => {
    const edit =
      editable &&
      button(
        {
          "aria-label": `Change where ${rule.pattern} publishes`,
          "data-keep": `edit-${rule.id}`,
          onclick: (event) => {
            target = rule.target.kind === "instance" ? "instance" : `repo:${rule.linkedRepoId}`;
            editing = rule;
            editingDialog.querySelector(".hv-dialog-title")!.textContent = `Edit the rule for ${rule.pattern}`;
            redraw(editingDialog.querySelector("[data-slot=targets]")!, destinations());
            openDialog(editingDialog, event.currentTarget as HTMLElement);
          },
        },
        "Edit",
      );
    const remove = button(
      {
        variant: "danger",
        "data-needs": "lexicons:publish",
        "aria-label": `Delete the rule for ${rule.pattern}`,
        "data-keep": `delete-${rule.id}`,
        onclick: (event) => {
          deleting = rule;
          deletingDialog.querySelector(".hv-dialog-title")!.textContent = `Delete the rule for ${rule.pattern}?`;
          openDialog(deletingDialog, event.currentTarget as HTMLElement);
        },
      },
      "Delete",
    );
    return h(
      "li",
      null,
      h(
        "article",
        { class: "hv-row" },
        h(
          "div",
          { class: "hv-row-main" },
          h("div", { class: "hv-row-head" }, h("h2", { class: "hv-row-title hv-mono" }, rule.pattern), h("span", { class: "hv-inline" })),
          h(
            "dl",
            { class: "hv-facts" },
            fact("publishes to", [
              rule.target.did ? identity(api, rule.target.handle ? `@${rule.target.handle}` : undefined, rule.target.did) : h("span", null, targetName(rule.target)),
              !rule.target.available && h("span", { class: "hv-sub hv-danger-text" }, rule.target.reason ?? "unavailable"),
            ]),
            fact("lexicons", String(rule.lexicons)),
          ),
          h("div", { class: "hv-row-foot" }, edit, remove),
          editable
            ? switchRow({
                label: ["Publish automatically", h("span", { class: "hv-visually-hidden" }, `: ${rule.pattern}`)],
                description: "Publishes each covered lexicon when it changes.",
                checked: rule.autoPublish,
                loading: busy === rule.id,
                keep: `auto-${rule.id}`,
                onChange: (on) => void toggle(rule, on),
              })
            : h(
                "p",
                { class: "hv-sub" },
                badge(rule.autoPublish ? "automatic" : "by hand", rule.autoPublish ? "success" : "neutral"),
                " Changing a rule needs a newer HappyView release.",
              ),
        ),
      ),
    );
  };

  const setup = () => {
    const instance = available().find((t) => t.kind === "instance");
    const repos = available().filter((t) => t.kind === "linked_repo");
    const step = (title: string, words: Child, href: string, label: string) =>
      h(
        "div",
        { class: "hv-setup-step" },
        h("span", { class: "hv-setting-label" }, title),
        words,
        h("a", { class: "hv-button", href: `${basePath}${href}` }, h("span", { class: "hv-button-body" }, label)),
      );
    return h(
      "section",
      { class: "hv-section hv-setup", "aria-labelledby": "publish-setup-heading" },
      h("h2", { id: "publish-setup-heading", class: "hv-setup-title" }, available().some((t) => t.canUnpublish) ? "No account can be published to" : "Set up an account to publish to"),
      h("p", { class: "hv-sub" }, "Lexicons are published as records in an account's repo. Set up one of these, then add a publishing rule."),
      step("The instance's account", h("p", { class: "hv-sub" }, instance?.reason ?? "The instance has no identity of its own yet."), corePaths.serviceIdentity(), "Open Service Identity →"),
      step(
        "A linked repo",
        repos.length === 0
          ? h("p", { class: "hv-sub" }, "No repos are linked.")
          : h(
              "ul",
              { class: "hv-plain-list" },
              repos.map((repo) =>
                h(
                  "li",
                  null,
                  repo.did ? nameOf(repo.did) : targetName(repo),
                  h("span", { class: "hv-sub" }, ` ${repo.linkedRepoId ? (repo.reason ?? "can't be published to.") : "You can't see why without the linked-repos:read permission."}`),
                ),
              ),
            ),
        corePaths.linkedRepos(),
        "Link a repo →",
      ),
    );
  };

  const orphanSection = (list: OrphanedPublication[]) =>
    list.length > 0 &&
    h(
      "section",
      { class: "hv-section", "aria-labelledby": "publish-orphans-heading" },
      h("h2", { id: "publish-orphans-heading", class: "hv-section-title" }, "published records without a lexicon"),
      h("p", { class: "hv-sub" }, "These lexicons were deleted after they were published. Their records stay until they're unpublished."),
      list.map((o) =>
        h(
          "div",
          { class: "hv-setting" },
          h("div", { class: "hv-setting-text" }, h("span", { class: "hv-setting-label hv-mono hv-break" }, o.nsid), h("p", { class: "hv-sub" }, "In ", nameOf(o.did))),
          button(
            {
              variant: "danger",
              "data-needs": "lexicons:publish",
              "aria-label": `Unpublish ${o.nsid}`,
              "data-keep": `unpublish-${o.nsid}`,
              onclick: (event) => {
                orphan = o;
                unpublishing.querySelector(".hv-dialog-title")!.textContent = `Unpublish ${o.nsid}?`;
                openDialog(unpublishing, event.currentTarget as HTMLElement);
              },
            },
            "Unpublish",
          ),
        ),
      ),
    );

  const draw = () => {
    const state = rules.get();
    const left = orphans.get();
    add.hidden = state.status === "error" || needsSetup();
    redraw(
      slot,
      pending(state, "publishing rules", rules.reload, 3) ??
        (state.status === "ready" && [
          needsSetup() && setup(),
          state.data.length === 0
            ? !needsSetup() && emptyState("No publishing rules yet", h("p", null, "Add a * rule to publish every lexicon to one account."))
            : [
                h("p", { class: "hv-sub" }, "The most specific rule that matches a lexicon publishes it."),
                h("ul", { class: "hv-rows", "data-wide": "grid", "aria-label": "Publishing rules" }, state.data.map(row)),
                !state.data.some((r) => r.pattern === "*") && h("p", { class: "hv-sub" }, "Lexicons no rule matches aren't published."),
              ],
          left.status === "ready" && orphanSection(left.data),
        ]),
    );
  };

  const drawPattern = () => {
    const pattern = patternInput.value;
    const problem = patternProblem(pattern);
    const state = lexicons.get();
    const publishable = state.status === "ready" ? state.data.filter((l) => l.source !== "network" && l.source !== "plugin").map((l) => l.nsid) : [];
    const existing = rules.get();
    const others = existing.status === "ready" ? existing.data.map((r) => r.pattern) : [];
    const coverage = coverageOf(pattern, others, publishable);
    fieldMessage(patternField, {
      error: pattern && problem ? problem : null,
      helper: !pattern || problem ? "*, a prefix ending .*, or one NSID. It can't be changed later." : `${coverageText(coverage)} It can't be changed later.`,
    });
  };
  const drawAuto = () =>
    redraw(
      adding.querySelector("[data-slot=auto]")!,
      switchRow({
        label: "Publish automatically",
        checked: auto,
        keep: "auto",
        onChange: (on) => {
          auto = on;
          drawAuto();
        },
      }),
    );

  patternInput.addEventListener("input", drawPattern, { signal });
  add.addEventListener(
    "click",
    () => {
      patternInput.value = "";
      const first = available().findIndex((t) => t.available && (t.kind === "instance" || t.linkedRepoId));
      target = first === -1 ? "instance" : targetKey(available()[first]!, first);
      auto = true;
      drawPattern();
      redraw(adding.querySelector("[data-slot=targets]")!, destinations());
      drawAuto();
      openDialog(adding, add);
    },
    { signal },
  );
  confirming(
    adding,
    async () => {
      const problem = patternProblem(patternInput.value);
      if (problem) throw new Error(problem);
      if (!chosen()?.available) throw new Error("Choose an account that can be published to.");
      await api.createPublishingRule({ pattern: patternInput.value.trim(), ...ruleInput(), autoPublish: auto });
      rules.reload();
    },
    {},
    signal,
  );
  confirming(
    editingDialog,
    async () => {
      if (!editing) return;
      if (!chosen()?.available) throw new Error("Choose an account that can be published to.");
      await api.updatePublishingRule(editing.id, ruleInput());
      rules.reload();
    },
    {},
    signal,
  );
  confirming(
    unpublishing,
    async () => {
      if (!orphan) return;
      await api.unpublishLexicon(orphan.nsid);
      orphans.reload();
    },
    { after: focusToolbar },
    signal,
  );
  confirming(
    deletingDialog,
    async () => {
      if (!deleting) return;
      await api.deletePublishingRule(deleting.id);
      rules.reload();
    },
    { after: focusToolbar },
    signal,
  );
  draw();
});
