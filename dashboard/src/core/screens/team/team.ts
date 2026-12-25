import { openDialog } from "@happyview/design-system/behaviors";
import { profileFor } from "../../data/actors";
import type { TeamMember } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { identity } from "../../dom/controls";
import { button, emptyState, fact, h, redraw } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { pending, resource } from "../../dom/resource";
import { onInstance } from "../../shell/instanceFrame";
import { accountChecker } from "../../ui/accountCheck";
import { permissionPicker, type Picker } from "../../ui/picker";
import { permissionDiff } from "../../ui/permissionRules";
import { actorTypeahead } from "../../ui/typeahead";
import { focusToolbar } from "../toolbar";
import { resolveViewer, teamActions } from "./viewer";

/**
 * Settings › Team: who may administer this instance, and with what. Add a
 * member by handle or DID from a template, change a member's permissions,
 * or remove them. The owner's permissions are everything and don't change;
 * nobody changes their own. Each action shows only to a viewer who holds its
 * users:* permission. With no template HappyView grants Viewer, so the
 * menu's first choice says so. The owner can hand ownership to another
 * member, except where a hosting platform's account is the owner.
 */
onInstance("[data-screen=team]", (root, { api, viewerDid, extensions }, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const addSlot = $<HTMLElement>("[data-slot=add]");
  const add = $<HTMLButtonElement>("[data-action=add]");
  const slot = $<HTMLElement>("[data-slot=members]");
  const adding = $<HTMLDialogElement>("#team-add");
  const editingDialog = $<HTMLDialogElement>("#team-permissions");
  const removing = $<HTMLDialogElement>("#team-remove");
  const owning = $<HTMLDialogElement>("#team-owner");
  const editable = api.capabilities.patchRequests;
  let template = "";
  let editing: TeamMember | null = null;
  let target: TeamMember | null = null;
  let picker: Picker | undefined;
  let pickerRun: AbortController | undefined;

  redraw($("[data-slot=note]"), extensions?.teamNote?.());
  const team = resource(() => api.listTeam(), () => draw(), signal);
  const catalog = resource(() => api.getPermissionCatalog(), () => draw(), signal);

  const templates = () => {
    const state = catalog.get();
    return state.status === "ready" ? state.data.templates : [];
  };
  const permissions = () => {
    const state = catalog.get();
    return state.status === "ready" ? state.data.permissions : [];
  };
  const viewer = () => resolveViewer(team.get(), viewerDid);
  const nameOf = (member: TeamMember) => (member.handle ? `@${member.handle}` : member.did);

  /** The member's display name, from the instance's read of their profile record, above their handle and DID. */
  const memberIdentity = (member: TeamMember) => {
    const shown = identity(api, member.handle ? `@${member.handle}` : undefined, member.did);
    if (!member.handle) return shown;
    void profileFor(api, member.did).then(({ displayName }) => {
      if (!displayName || signal.aborted) return;
      const name = shown.querySelector(".hv-identity-name")!;
      name.textContent = displayName;
      name.after(h("span", { class: "hv-identity-did" }, `@${member.handle}`));
    });
    return shown;
  };

  const row = (member: TeamMember) => {
    const me = viewer();
    const { canChange, canRemove } = teamActions(me);
    const self = me.did === member.did;
    const total = permissions().length;
    const held = member.isSuper ? total : member.permissions.filter((k) => permissions().some((p) => p.key === k)).length;
    const name = nameOf(member);
    return h(
      "li",
      null,
      h(
        "article",
        { class: "hv-row" },
        h(
          "div",
          { class: "hv-row-main" },
          h(
            "div",
            { class: "hv-row-head" },
            h("h2", { class: "hv-row-title" }, memberIdentity(member)),
            h("span", { class: "hv-inline" }, member.isSuper && badge("owner", "accent"), self && badge("you")),
          ),
          h(
            "dl",
            { class: "hv-facts" },
            fact("permissions", total ? `${held} of ${total}` : member.isSuper ? "every permission" : String(member.permissions.length)),
            fact("last active", member.lastUsedAt ? stacked(member.lastUsedAt) : h("span", { class: "hv-muted" }, "never")),
            fact("added at", stacked(member.createdAt)),
          ),
          h(
            "div",
            { class: "hv-row-foot" },
            !member.isSuper &&
              !self &&
              canChange &&
              editable &&
              catalog.get().status === "ready" &&
              button(
                {
                  "aria-label": `Change ${name}'s permissions`,
                  "data-keep": `permissions-${member.id}`,
                  onclick: (event) => {
                    editing = member;
                    editingDialog.querySelector(".hv-dialog-title")!.textContent = `Permissions for ${name}`;
                    editingDialog.querySelector<HTMLElement>("[data-slot=unknown]")!.hidden = !viewer().unknown;
                    pickerRun?.abort();
                    pickerRun = new AbortController();
                    signal.addEventListener("abort", () => pickerRun?.abort(), { signal: pickerRun.signal });
                    picker = permissionPicker(editingDialog.querySelector("[data-permission-picker]")!, { catalog: permissions(), grantable: viewer().holds }, pickerRun.signal);
                    picker.set(new Set(member.permissions), member.permissions);
                    openDialog(editingDialog, event.currentTarget as HTMLElement);
                  },
                },
                "Permissions",
              ),
            !member.isSuper &&
              me.all &&
              api.capabilities.ownerTransfer &&
              button(
                {
                  "aria-label": `Make ${name} the owner`,
                  "data-keep": `owner-${member.id}`,
                  onclick: (event) => {
                    target = member;
                    owning.querySelector(".hv-dialog-title")!.textContent = `Make ${name} the owner?`;
                    openDialog(owning, event.currentTarget as HTMLElement);
                  },
                },
                "Make owner",
              ),
            !member.isSuper &&
              !self &&
              canRemove &&
              button(
                {
                  variant: "danger",
                  "aria-label": `Remove ${name}`,
                  "data-keep": `remove-${member.id}`,
                  onclick: (event) => {
                    target = member;
                    removing.querySelector(".hv-dialog-title")!.textContent = `Remove ${name}?`;
                    openDialog(removing, event.currentTarget as HTMLElement);
                  },
                },
                "Remove",
              ),
          ),
        ),
      ),
    );
  };

  const draw = () => {
    const state = team.get();
    addSlot.hidden = state.status === "error" || !teamActions(viewer()).canAdd;
    redraw(
      slot,
      pending(state, "the team", team.reload, 3) ??
        (state.status === "ready" &&
          (state.data.length === 0 ? emptyState("No admins yet") : h("ul", { class: "hv-rows", "data-wide": "grid", "aria-label": "Team" }, state.data.map(row)))),
    );
  };

  const viewerTemplate = () => templates().find((t) => t.key === "viewer");
  const grants = () => {
    const chosen = templates().find((t) => t.key === template);
    adding.querySelector("#team-template-helper")!.textContent = `Grants ${(chosen ?? viewerTemplate())?.permissions.length ?? 0} permissions. Change them after adding.`;
  };
  const drawTemplate = () => {
    const shown = viewerTemplate();
    redraw(
      adding.querySelector("[data-slot=template]")!,
      choiceMenu({
        id: "team-template",
        labelledby: "team-template-label",
        describedby: "team-template-helper",
        value: template,
        options: [{ value: "", label: shown ? `No template: ${shown.label}` : "No template: Viewer" }, ...templates().map((t) => ({ value: t.key, label: t.label }))],
        onSelect: (value) => {
          template = value;
          grants();
        },
      }),
    );
    grants();
  };

  const check = accountChecker(api, adding.querySelector("[data-slot=check]")!, () => adding.dispatchEvent(new Event("input")), signal);
  const typeahead = actorTypeahead(adding.querySelector("[data-typeahead]")!, { onInput: (value) => check.check(value) }, signal);

  add.addEventListener(
    "click",
    () => {
      drawTemplate();
      openDialog(adding, add);
    },
    { signal },
  );
  adding.addEventListener(
    "hv-dialog-close",
    () => {
      typeahead.set("");
      check.check("");
      template = "";
    },
    { signal },
  );
  confirming(
    adding,
    async () => {
      const found = check.state();
      if (found.state !== "confirmed") throw new Error("Wait for the account to be checked.");
      await api.addTeamMember(found.did, template || undefined);
      team.reload();
    },
    { ready: () => check.state().state === "confirmed" },
    signal,
  );
  confirming(
    editingDialog,
    async () => {
      if (!editing || !picker) return;
      const diff = permissionDiff(editing.permissions.filter((k) => permissions().some((p) => p.key === k)), picker.get());
      if (diff.added.length === 0 && diff.removed.length === 0) return;
      await api.updateTeamPermissions(editing.id, { grant: diff.added, revoke: diff.removed });
      team.reload();
    },
    {},
    signal,
  );
  confirming(
    owning,
    async () => {
      if (!target) return;
      await api.transferOwnership(target.id);
      team.reload();
    },
    { after: focusToolbar },
    signal,
  );
  confirming(
    removing,
    async () => {
      if (!target) return;
      await api.removeTeamMember(target.id);
      team.reload();
    },
    { after: focusToolbar },
    signal,
  );
  draw();
});
