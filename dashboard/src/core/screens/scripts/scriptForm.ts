import { composeScriptId, isHandlerTrigger, isRepoEvent, isScriptTrigger, scriptTarget, suffixProblem } from "../../data/handlers";
import { isLocked, type LexiconSummary, type ScriptDetail, type ScriptTrigger } from "../../data/types";
import { copyButton } from "../../dom/copy";
import { fact, h, redraw } from "../../dom/h";
import { host } from "../../dom/host";
import { choiceMenu } from "../../dom/menu";
import { resource, viewState } from "../../dom/resource";
import { saveBar } from "../../dom/saveBar";
import { unsavedGuard } from "../../dom/unsaved";
import { corePaths, resolveCoreRoute } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { codeEditor, editorLanguage } from "../../ui/code/editor";
import { followDeclarations } from "./editorDeclarations";
import { DESCRIPTION_MAX, hookChoices, lexiconsFor, SCRIPT_TRIGGERS, saveScriptEdit, scriptProblem, TRIGGER_OPTIONS, type HookChoice } from "./rules";

type Loaded = { lexicons: LexiconSummary[]; scripts: { id: string }[]; languages: string[]; script: ScriptDetail | null; hooks: HookChoice[] };
type Fields = { trigger: ScriptTrigger; nsid: string; jobType: string; hook: string; language: string; description: string; body: string };

/**
 * Add a script (POST /admin/scripts), or edit one saved on this instance
 * (PATCH /admin/scripts/{id}, with only what changed). A new script picks its
 * trigger, then the lexicon, job type, or plugin hook it runs for; an edit
 * keeps both, since they are its id. A script a project file defines is
 * refused here, as the API refuses it.
 */
onInstance("[data-screen=script-form]", (root, instance, signal) => {
  const route = resolveCoreRoute(relativePath(instance));
  const editing = route.screen === "script-edit" ? route.id : undefined;
  const prefill = route.screen === "new-script" ? route.id : undefined;
  const { api } = instance;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const state = $<HTMLElement>("[data-slot=state]");
  const header = $<HTMLElement>(".hv-page-header");
  const data = resource<Loaded>(
    async () => {
      const [lexicons, scripts, languages, script, hooks] = await Promise.all([
        api.listLexicons(),
        api.listScripts(),
        // A release without the languages route still runs Lua.
        api.listScriptLanguages().catch(() => ["lua"]),
        editing ? api.getScript(editing) : Promise.resolve(null),
        // Without the plugins, there are no hooks to offer, and the rest still works.
        editing
          ? Promise.resolve([])
          : api.listPlugins().then(
              (p) => hookChoices(p.plugins),
              () => [],
            ),
      ]);
      return { lexicons, scripts, languages, script, hooks };
    },
    draw,
    signal,
  );
  let started = false;

  function draw(): void {
    const loaded = data.get();
    const waiting = viewState(loaded, editing ? "this script" : "the lexicons", data.reload);
    redraw(state, waiting);
    header.hidden = waiting !== null;
    if (loaded.status !== "ready" || started) return;
    started = true;
    $("[data-slot=title]").textContent = editing ? "Edit script" : "Add script";
    $<HTMLElement>("[data-slot=subtitle]").hidden = !editing;
    if (editing) {
      $("[data-slot=id]").textContent = editing;
      redraw($("[data-slot=copy]"), copyButton($<HTMLTemplateElement>("template[data-copy]"), editing, "Copy"));
    }
    const script = loaded.data.script;
    if (script && isLocked(script)) {
      const locked = $<HTMLElement>("[data-slot=locked]");
      locked.replaceChildren(
        "Defined in ",
        h("span", { class: "hv-mono" }, script.path ?? ""),
        script.locked === true ? " on the instance's own disk. Change it there." : ". Change it there and deploy.",
      );
      locked.hidden = false;
      return;
    }
    form(root, instance, loaded.data, editing, prefill, signal);
  }
  draw();
});

function form(
  root: HTMLElement,
  { api, basePath }: CoreInstance,
  { lexicons, scripts, languages, script, hooks }: Loaded,
  editing: string | undefined,
  prefill: string | undefined,
  signal: AbortSignal,
): void {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const element = $<HTMLFormElement>("[data-slot=form]");
  const jobField = $<HTMLElement>("[data-slot=job]");
  const jobType = $<HTMLInputElement>("#script-job-type");
  const jobError = $<HTMLElement>("#script-job-type-error");
  const hookField = $<HTMLElement>("[data-slot=hook]");
  const hookHelper = $<HTMLElement>("#script-hook-helper");
  const lexiconField = $<HTMLElement>("[data-slot=lexicon]");
  const lexiconHelper = $<HTMLElement>("#script-lexicon-helper");
  const languageHelper = $<HTMLElement>("#script-language-helper");
  const description = $<HTMLInputElement>("#script-description");
  const count = $<HTMLElement>("#script-description-helper");
  const taken = $<HTMLElement>("[data-slot=taken]");
  const back = $<HTMLAnchorElement>("[data-slot=back]");
  const start = scriptTarget(script?.id ?? prefill ?? "");
  const project = script?.source === "project";

  const initial: Fields = {
    trigger:
      start.kind === "lexicon" || start.kind === "event" ? start.trigger : start.kind === "job" ? "job.run" : start.kind === "hook" ? "hook" : "record.index",
    nsid: start.kind === "lexicon" ? start.nsid : "",
    jobType: start.kind === "job" ? start.type : "",
    hook: start.kind === "hook" ? start.hook : "",
    language: script?.language ?? (languages.includes("lua") ? "lua" : (languages[0] ?? "lua")),
    description: script?.description ?? "",
    body: script?.body ?? "",
  };
  let fields: Fields = { ...initial };
  let busy = false;
  let failure: string | null = null;
  let stopDeclarations = () => {};
  signal.addEventListener("abort", () => stopDeclarations());

  const editor = codeEditor(
    {
      label: "Script source",
      value: fields.body,
      language: editorLanguage(fields.language),
      onChange: (body) => {
        fields.body = body;
        sync();
      },
    },
    signal,
  );
  $("[data-slot=editor]").append(editor.element);
  back.href = `${basePath}${editing ? corePaths.script(editing) : corePaths.scripts()}`;
  back.textContent = editing ? "Back to the script" : "Back to scripts";

  const derived = () => {
    const choices = lexiconsFor(fields.trigger, lexicons);
    const chosen = choices.some((l) => l.nsid === fields.nsid) ? fields.nsid : "";
    const suffix = fields.trigger === "job.run" ? fields.jobType : fields.trigger === "hook" ? fields.hook : isRepoEvent(fields.trigger) ? "" : chosen;
    // A saved script keeps its id, even one the grammar refuses today.
    const missing = editing ? null : suffixProblem(fields.trigger, suffix);
    const id = editing ?? (missing ? "" : composeScriptId(fields.trigger, suffix));
    return {
      choices,
      chosen,
      missing,
      id,
      taken: !editing && id !== "" && scripts.some((s) => s.id === id),
      problem: scriptProblem({ missing, body: fields.body, description: fields.description }),
    };
  };
  const dirty = () =>
    fields.trigger !== initial.trigger ||
    fields.nsid !== initial.nsid ||
    fields.jobType !== initial.jobType ||
    fields.hook !== initial.hook ||
    fields.language !== initial.language ||
    fields.description.trim() !== initial.description.trim() ||
    fields.body !== initial.body;

  const discard = () => {
    fields = { ...initial };
    failure = null;
    jobType.value = fields.jobType;
    description.value = fields.description;
    editor.set(fields.body);
    language();
    target();
  };
  const bar = saveBar(
    $("[data-slot=save-bar]"),
    { label: editing ? "Save the script" : "Add the script", onDiscard: discard, onSave: () => element.requestSubmit() },
    signal,
  );
  const guard = unsavedGuard($<HTMLDialogElement>("#script-unsaved"), discard, signal);

  /** What the script runs for: fixed facts for an edit, else the trigger and its lexicon, job type, or hook. */
  const target = () => {
    const { choices, chosen, missing } = derived();
    $<HTMLElement>("[data-slot=target]").hidden = Boolean(editing);
    if (editing) {
      redraw(
        $("[data-slot=facts]"),
        script &&
          start.kind === "lexicon" &&
          h(
            "dl",
            { class: "hv-facts" },
            fact("Trigger", h("span", { class: "hv-mono" }, script.trigger)),
            fact("Lexicon", h("span", { class: "hv-mono" }, script.nsid)),
          ),
      );
      sync();
      return;
    }
    redraw(
      $("[data-slot=trigger]"),
      choiceMenu({
        id: "script-trigger",
        labelledby: "script-trigger-label",
        value: fields.trigger,
        options: TRIGGER_OPTIONS,
        onSelect: (value) => {
          if (!isScriptTrigger(value)) return;
          fields.trigger = value;
          target();
        },
      }),
    );
    jobField.hidden = fields.trigger !== "job.run";
    hookField.hidden = fields.trigger !== "hook";
    lexiconField.hidden = !isHandlerTrigger(fields.trigger);
    const jobProblem = fields.jobType && missing ? missing : null;
    jobField.classList.toggle("hv-field--invalid", Boolean(jobProblem));
    jobError.textContent = jobProblem ?? "";
    jobError.hidden = !jobProblem;
    if (jobProblem) jobType.setAttribute("aria-invalid", "true");
    else jobType.removeAttribute("aria-invalid");
    jobType.setAttribute("aria-describedby", jobProblem ? "script-job-type-error script-job-type-helper" : "script-job-type-helper");
    const hookWords = hooks.length === 0 ? "No installed plugin declares a hook." : hooks.find((x) => x.suffix === fields.hook)?.description;
    hookHelper.textContent = hookWords ?? "";
    hookHelper.hidden = !hookWords;
    redraw(
      $("[data-slot=hook-menu]"),
      !hookField.hidden &&
        choiceMenu({
          id: "script-hook",
          labelledby: "script-hook-label",
          describedby: hookWords ? "script-hook-helper" : undefined,
          value: fields.hook,
          options: [{ value: "", label: "Choose a plugin hook" }, ...hooks.map((x) => ({ value: x.suffix, label: x.suffix }))],
          onSelect: (value) => {
            fields.hook = value;
            target();
          },
        }),
    );
    const lexiconWords = choices.length === 0 ? `No ${SCRIPT_TRIGGERS.find((t) => t.trigger === fields.trigger)?.type} lexicons on this instance.` : undefined;
    lexiconHelper.textContent = lexiconWords ?? "";
    lexiconHelper.hidden = !lexiconWords;
    redraw(
      $("[data-slot=lexicon-menu]"),
      !lexiconField.hidden &&
        choiceMenu({
          id: "script-lexicon",
          labelledby: "script-lexicon-label",
          describedby: lexiconWords ? "script-lexicon-helper" : undefined,
          value: chosen,
          options: [{ value: "", label: "Choose a lexicon" }, ...choices.map((l) => ({ value: l.nsid, label: l.nsid }))],
          onSelect: (value) => {
            fields.nsid = value;
            target();
          },
        }),
    );
    sync();
  };

  /** The language menu, the editor's grammar, and what its interpreter declares. */
  const language = () => {
    const options = [...new Set([...languages, fields.language])].sort().map((l) => ({ value: l, label: l }));
    const helper = project && script?.path ? `Saved into ${script.path}.` : null;
    languageHelper.textContent = helper ?? "";
    languageHelper.hidden = !helper;
    redraw(
      $("[data-slot=language]"),
      choiceMenu({
        id: "script-language",
        labelledby: "script-language-label",
        describedby: helper ? "script-language-helper" : undefined,
        disabled: project,
        value: fields.language,
        options,
        onSelect: (value) => {
          fields.language = value;
          language();
          sync();
        },
      }),
    );
    editor.language(editorLanguage(fields.language));
    stopDeclarations();
    stopDeclarations = followDeclarations(api, fields.language, (files) => editor.declarations(files));
  };

  function sync(): void {
    const { id, taken: isTaken, problem } = derived();
    editor.trigger(id || fields.trigger);
    count.textContent = `${fields.description.length} of ${DESCRIPTION_MAX}`;
    taken.hidden = !isTaken;
    if (isTaken) $<HTMLAnchorElement>("[data-slot=taken-link]").href = `${basePath}${corePaths.editScript(id)}`;
    const changed = dirty();
    bar({
      dirty: changed,
      saving: busy,
      saved: false,
      error: failure ?? (changed && fields.body && problem ? problem : undefined),
      saveDisabled: problem !== null || isTaken,
    });
    guard(changed && !busy);
  }

  jobType.addEventListener(
    "input",
    () => {
      fields.jobType = jobType.value;
      target();
    },
    { signal },
  );
  description.addEventListener(
    "input",
    () => {
      fields.description = description.value;
      sync();
    },
    { signal },
  );
  element.addEventListener(
    "submit",
    (event) => {
      event.preventDefault();
      const { id, taken: isTaken, problem } = derived();
      if (problem || isTaken || busy) return;
      busy = true;
      failure = null;
      sync();
      const current = { language: fields.language, body: fields.body, description: fields.description };
      const saving = editing
        ? saveScriptEdit(api, id, initial, current)
        : api.saveScript({ id, language: current.language, body: current.body, description: current.description.trim() || undefined });
      saving.then(
        () => {
          if (signal.aborted) return;
          guard(false);
          host().navigate(`${basePath}${corePaths.script(id)}`, { force: true });
        },
        (cause: unknown) => {
          if (signal.aborted) return;
          failure = cause instanceof Error ? cause.message : "The script wasn't saved. Try again.";
          busy = false;
          sync();
        },
      );
    },
    { signal },
  );

  jobType.value = fields.jobType;
  description.value = fields.description;
  element.hidden = false;
  language();
  target();
}
