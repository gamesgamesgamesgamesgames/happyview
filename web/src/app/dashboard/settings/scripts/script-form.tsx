"use client";

import { useEffect, useMemo, useRef, useState } from "react";

import { MonacoEditor } from "@/components/monaco-editor";
import { Badge } from "@/components/ui/badge";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectSeparator,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import type { LexiconSummary } from "@/types/lexicons";
import { getPlugins } from "@/lib/api";
import {
  defaultBodyFor,
  isDefaultBody,
  languageLabel,
} from "@/lib/script-templates";
import type { ScriptLanguage, TriggerKind } from "@/types/scripts";
import { TRIGGER_KIND_LABELS, parseTriggerId } from "@/types/scripts";

/**
 * Sentinel suffix used when the operator picks "Actor" in the lexicon
 * dropdown. Combined with `kind = "labeler.apply"` it yields the
 * `labeler.apply:_actor` trigger.
 */
export const ACTOR_SUFFIX = "_actor";

/**
 * Sentinel value for the source selector when the operator picks "Job".
 * The actual suffix is typed into a free-form input (the job type name).
 */
export const JOB_SOURCE = "_job";

/**
 * Sentinel value for the source selector when the operator picks identity,
 * account and sync events. The action picks both the kind and the event.
 */
export const ACCOUNT_SOURCE = "_account";

/**
 * Sentinel value for the source selector when the operator implements a
 * hook an installed plugin declares. The suffix is `<plugin>/<hook>`.
 */
export const HOOK_SOURCE = "_hook";

/** A plugin hook an installed plugin declares, as its trigger suffix names it. */
interface DeclaredHook {
  suffix: string;
  description: string | null;
}

function isAccountKind(kind: TriggerKind): boolean {
  return kind === "identity" || kind === "account" || kind === "repo";
}

/**
 * Where the script pages send the operator when they leave. The lexicon
 * detail page links here with `?lexicon=<nsid>` so adding several triggers
 * returns to that lexicon each time. The NSID is taken rather than a full
 * URL so the param can't be used to redirect off the dashboard.
 */
export function scriptsReturnHref(searchParams: URLSearchParams): string {
  const lexicon = searchParams.get("lexicon");
  return lexicon
    ? `/dashboard/lexicons/${encodeURIComponent(lexicon)}`
    : "/dashboard/settings/scripts";
}

export interface ScriptFormState {
  /** Trigger kind selector value (e.g. `record.create`). */
  kind: TriggerKind;
  /**
   * Suffix portion of the trigger id — usually an NSID (= a lexicon id),
   * or the literal `_actor` when `kind === "labeler.apply"` for
   * actor-level labels. For jobs, this is the user-typed job type name.
   */
  suffix: string;
  /**
   * Which source-selector value was chosen. Usually identical to `suffix`
   * (i.e. a lexicon NSID or `_actor`). For jobs this is `_job` while
   * `suffix` holds the free-form job type name.
   */
  source: string;
  description: string;
  body: string;
  /** The script's `script_type`: the language its interpreter runs. */
  language: ScriptLanguage;
}

/**
 * Build a `ScriptFormState` from a backend `id` string + body. Returns
 * defaults if the id is malformed (so the form still renders something
 * editable).
 */
export function stateFromScript(args: {
  id: string;
  description: string | null | undefined;
  body: string;
  language: ScriptLanguage;
}): ScriptFormState {
  const parsed = parseTriggerId(args.id);
  const kind = parsed?.kind ?? "record.index";
  const suffix = parsed?.suffix ?? "";
  let source = suffix;
  if (kind === "job.run") source = JOB_SOURCE;
  else if (kind === "hook") source = HOOK_SOURCE;
  else if (isAccountKind(kind)) source = ACCOUNT_SOURCE;
  else if (suffix === ACTOR_SUFFIX) source = ACTOR_SUFFIX;
  return {
    kind,
    suffix,
    source,
    description: args.description ?? "",
    body: args.body,
    language: args.language,
  };
}

/** Recompose the trigger id from `(kind, suffix)`. */
export function composeTriggerId(state: ScriptFormState): string {
  return `${state.kind}:${state.suffix}`;
}

// ---------------------------------------------------------------------------
// Trigger-kind options per lexicon type
// ---------------------------------------------------------------------------

interface ActionOption {
  kind: TriggerKind;
  label: string;
  /** For an action that names its event too: the trigger's suffix. */
  suffix?: string;
}

/** The value an action has in the picker. */
function actionValue(kind: TriggerKind, suffix?: string): string {
  return suffix ? `${kind}:${suffix}` : kind;
}

const ACTOR_ACTIONS: ActionOption[] = [
  { kind: "labeler.apply", label: TRIGGER_KIND_LABELS["labeler.apply"] },
];

const RECORD_ACTIONS: ActionOption[] = [
  { kind: "record.index", label: "Default handler (any action)" },
  { kind: "record.create", label: "On create" },
  { kind: "record.update", label: "On update" },
  { kind: "record.delete", label: "On delete" },
  { kind: "labeler.apply", label: "On label applied" },
];

const QUERY_ACTIONS: ActionOption[] = [
  { kind: "xrpc.query", label: "Query handler" },
];

const PROCEDURE_ACTIONS: ActionOption[] = [
  { kind: "xrpc.procedure", label: "Procedure handler" },
];

const JOB_ACTIONS: ActionOption[] = [{ kind: "job.run", label: "Job runner" }];

const HOOK_ACTIONS: ActionOption[] = [{ kind: "hook", label: "Plugin hook" }];

const ACCOUNT_ACTIONS: ActionOption[] = [
  { kind: "identity", suffix: "update", label: "Identity update" },
  { kind: "account", suffix: "update", label: "Any account event" },
  { kind: "account", suffix: "activate", label: "Account activated" },
  { kind: "account", suffix: "deactivate", label: "Account deactivated" },
  {
    kind: "account",
    suffix: "suspend",
    label: "Account suspended or taken down",
  },
  { kind: "account", suffix: "delete", label: "Account deleted" },
  { kind: "repo", suffix: "sync", label: "Repo resynced" },
];

const JOB_TYPE_PATTERN = /^[a-z0-9][a-z0-9._-]*$/;
const RESERVED_JOB_PREFIX = "happyview.";

/**
 * Why `value` cannot name a job, or `null` when it can. The same rules as the
 * server's trigger grammar, so the form never offers a save the server
 * refuses.
 */
export function jobTypeProblem(value: string): string | null {
  if (value.length === 0 || value.length > 128) {
    return "Between 1 and 128 characters.";
  }
  if (!JOB_TYPE_PATTERN.test(value)) {
    return "Lowercase letters, numbers, dots, hyphens, and underscores only.";
  }
  if (value.startsWith(RESERVED_JOB_PREFIX)) {
    return "The happyview. prefix is reserved for built-in jobs.";
  }
  if (value.endsWith(".test")) {
    return "A final .test segment is reserved for test files.";
  }
  return null;
}

export function isValidJobType(value: string): boolean {
  return jobTypeProblem(value) === null;
}

/**
 * Change the trigger kind, swapping the prefilled body along with it while
 * the operator has not touched it. Each kind reads its return value
 * differently, so a prefill written for one kind is wrong for another.
 */
function withKind(state: ScriptFormState, kind: TriggerKind): ScriptFormState {
  return {
    ...state,
    kind,
    body: isDefaultBody(state.body)
      ? defaultBodyFor(kind, state.language)
      : state.body,
  };
}

/**
 * Change the language, swapping an untouched prefill for that language's.
 * A body the operator wrote stays, for them to port or to switch back to.
 */
export function withLanguage(
  state: ScriptFormState,
  language: ScriptLanguage,
): ScriptFormState {
  return {
    ...state,
    language,
    body: isDefaultBody(state.body)
      ? defaultBodyFor(state.kind, language)
      : state.body,
  };
}

function actionsFor(
  source: string,
  lexicons: LexiconSummary[],
): ActionOption[] {
  if (source === ACTOR_SUFFIX) return ACTOR_ACTIONS;
  if (source === JOB_SOURCE) return JOB_ACTIONS;
  if (source === ACCOUNT_SOURCE) return ACCOUNT_ACTIONS;
  if (source === HOOK_SOURCE) return HOOK_ACTIONS;
  const lex = lexicons.find((l) => l.id === source);
  if (!lex) return [];
  switch (lex.lexicon_type) {
    case "record":
      return RECORD_ACTIONS;
    case "query":
      return QUERY_ACTIONS;
    case "procedure":
      return PROCEDURE_ACTIONS;
    default:
      return [];
  }
}

// ---------------------------------------------------------------------------
// Form
// ---------------------------------------------------------------------------

/**
 * Shared form for create + edit. The trigger id is the row's PK and
 * can't change after creation — to "rename" you delete and recreate.
 *
 * - When `idLocked` is true (detail page): the trigger id is rendered
 *   as plain text; only description + body are editable.
 * - When `idLocked` is false (new page): a Lexicon picker (with
 *   `Actor` at the top, then a divider, then every stored lexicon)
 *   composes the suffix; an Action picker filtered to the selected
 *   lexicon's type composes the kind.
 */
export function ScriptForm({
  state,
  onChange,
  idLocked,
  lexicons,
  lexiconsLoading,
  readOnly,
  languages,
}: {
  state: ScriptFormState;
  onChange: (next: ScriptFormState) => void;
  idLocked?: boolean;
  /** Required when `idLocked` is false; ignored otherwise. */
  lexicons?: LexiconSummary[];
  /** True while the lexicon list is being fetched. */
  lexiconsLoading?: boolean;
  /** For a script a project file owns: everything shows, nothing edits. */
  readOnly?: boolean;
  /**
   * The installed languages to pick from, for a script not yet created. A
   * stored script keeps its language, so the detail page passes none.
   */
  languages?: ScriptLanguage[];
}) {
  return (
    <div className="flex flex-col flex-1 min-h-0 gap-4">
      {idLocked ? (
        <LockedTrigger triggerId={composeTriggerId(state)} />
      ) : (
        <TriggerComposer
          state={state}
          onChange={onChange}
          lexicons={lexicons ?? []}
          lexiconsLoading={lexiconsLoading}
        />
      )}

      {languages && languages.length > 1 && (
        <div className="flex flex-col gap-1">
          <Label htmlFor="language" className="text-xs">
            Language
          </Label>
          <Select
            value={state.language}
            onValueChange={(v) => onChange(withLanguage(state, v))}
          >
            <SelectTrigger id="language" className="w-48">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {languages.map((language) => (
                <SelectItem key={language} value={language}>
                  {languageLabel(language)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      )}

      <div className="flex flex-col gap-1">
        <Label htmlFor="description" className="text-xs">
          Description (optional)
        </Label>
        <Textarea
          id="description"
          value={state.description}
          onChange={(e) => onChange({ ...state, description: e.target.value })}
          readOnly={readOnly}
          maxLength={300}
          rows={2}
          placeholder="What does this script do?"
          className="text-sm"
        />
      </div>

      <div className="flex flex-col flex-1 min-h-[300px] gap-1">
        <Label htmlFor="body" className="text-xs">
          {languageLabel(state.language)} body
        </Label>
        <div className="border rounded-md flex-1 min-h-[300px] overflow-hidden">
          <MonacoEditor
            value={state.body}
            onChange={(v) => onChange({ ...state, body: v })}
            language={state.language}
            trigger={state.suffix ? composeTriggerId(state) : undefined}
            readOnly={readOnly}
            className="h-full"
          />
        </div>
      </div>
    </div>
  );
}

function LockedTrigger({ triggerId }: { triggerId: string }) {
  return (
    <div className="flex flex-col gap-1">
      <Label className="text-xs">Trigger</Label>
      <p className="font-mono text-sm">{triggerId}</p>
    </div>
  );
}

function TriggerComposer({
  state,
  onChange,
  lexicons,
  lexiconsLoading,
}: {
  state: ScriptFormState;
  onChange: (next: ScriptFormState) => void;
  lexicons: LexiconSummary[];
  lexiconsLoading?: boolean;
}) {
  const sortedLexicons = useMemo(
    () => [...lexicons].sort((a, b) => a.id.localeCompare(b.id)),
    [lexicons],
  );
  const actions = useMemo(
    () => actionsFor(state.source, lexicons),
    [state.source, lexicons],
  );

  const isJob = state.source === JOB_SOURCE;
  const isHook = state.source === HOOK_SOURCE;
  const [hooks, setHooks] = useState<DeclaredHook[] | null>(null);
  useEffect(() => {
    if (!isHook || hooks !== null) return;
    let cancelled = false;
    getPlugins()
      .then((response) => {
        if (cancelled) return;
        setHooks(
          response.plugins.flatMap((plugin) =>
            (plugin.hooks ?? []).map((hook) => ({
              suffix: `${plugin.id}/${hook.name}`,
              description: hook.description ?? null,
            })),
          ),
        );
      })
      .catch(() => {
        if (!cancelled) setHooks([]);
      });
    return () => {
      cancelled = true;
    };
  }, [isHook, hooks]);
  const jobProblem =
    state.suffix.length > 0 ? jobTypeProblem(state.suffix) : null;

  const stateRef = useRef(state);
  useEffect(() => {
    stateRef.current = state;
  });

  useEffect(() => {
    if (actions.length === 0) return;
    const current = stateRef.current;
    if (!actions.some((a) => a.kind === current.kind)) {
      onChange({
        ...withKind(current, actions[0].kind),
        ...(actions[0].suffix ? { suffix: actions[0].suffix } : {}),
      });
    }
  }, [actions, onChange]);

  function handleSourceChange(next: string) {
    if (next === JOB_SOURCE) {
      onChange({
        ...withKind(state, "job.run"),
        source: JOB_SOURCE,
        suffix: "",
      });
      return;
    }
    if (next === HOOK_SOURCE) {
      onChange({
        ...withKind(state, "hook"),
        source: HOOK_SOURCE,
        suffix: "",
      });
      return;
    }
    if (next === ACCOUNT_SOURCE) {
      const first = ACCOUNT_ACTIONS[0];
      onChange({
        ...withKind(state, first.kind),
        source: ACCOUNT_SOURCE,
        suffix: first.suffix ?? "",
      });
      return;
    }
    const nextActions = actionsFor(next, lexicons);
    const nextKind = nextActions.some((a) => a.kind === state.kind)
      ? state.kind
      : (nextActions[0]?.kind ?? state.kind);
    onChange({
      ...withKind(state, nextKind),
      source: next,
      suffix: next,
    });
  }

  const triggerPreview =
    state.suffix && actions.length > 0 ? composeTriggerId(state) : null;

  return (
    <>
      <div className="grid gap-4 sm:grid-cols-2">
        <div className="flex flex-col gap-1">
          <Label htmlFor="source-pick" className="text-xs">
            Trigger source
          </Label>
          <Select value={state.source} onValueChange={handleSourceChange}>
            <SelectTrigger id="source-pick" size="sm" className="w-full">
              <SelectValue placeholder="Choose a source" />
            </SelectTrigger>
            <SelectContent>
              <SelectGroup>
                <SelectItem value={ACTOR_SUFFIX}>
                  Actor
                  <span className="text-muted-foreground ml-2 text-xs">
                    (labels on bare DIDs)
                  </span>
                </SelectItem>
                <SelectItem value={JOB_SOURCE}>
                  Job
                  <span className="text-muted-foreground ml-2 text-xs">
                    (background job runner)
                  </span>
                </SelectItem>
                <SelectItem value={ACCOUNT_SOURCE}>
                  Accounts
                  <span className="text-muted-foreground ml-2 text-xs">
                    (identity, account and sync events)
                  </span>
                </SelectItem>
                <SelectItem value={HOOK_SOURCE}>
                  Plugin hook
                  <span className="text-muted-foreground ml-2 text-xs">
                    (a trigger an installed plugin declares)
                  </span>
                </SelectItem>
              </SelectGroup>
              <SelectSeparator />
              <SelectGroup>
                <SelectLabel className="text-xs">Lexicons</SelectLabel>
                {lexiconsLoading ? (
                  <SelectItem value="__loading__" disabled>
                    Loading…
                  </SelectItem>
                ) : sortedLexicons.length === 0 ? (
                  <SelectItem value="__no_lexicons__" disabled>
                    No lexicons yet
                  </SelectItem>
                ) : (
                  sortedLexicons.map((lex) => (
                    <SelectItem key={lex.id} value={lex.id}>
                      <span className="font-mono">{lex.id}</span>
                      <span className="text-muted-foreground ml-2 text-xs">
                        ({lex.lexicon_type})
                      </span>
                    </SelectItem>
                  ))
                )}
              </SelectGroup>
            </SelectContent>
          </Select>
          <p className="text-xs text-muted-foreground">
            What fires this script: a lexicon event, a label, or a background
            job.
          </p>
        </div>
        <div className="flex flex-col gap-1">
          {isHook ? (
            <>
              <Label htmlFor="hook-pick" className="text-xs">
                Plugin hook
              </Label>
              <Select
                value={state.suffix || undefined}
                onValueChange={(v) => onChange({ ...state, suffix: v })}
              >
                <SelectTrigger id="hook-pick" size="sm" className="w-full">
                  <SelectValue placeholder="Choose a plugin hook" />
                </SelectTrigger>
                <SelectContent>
                  {hooks === null ? (
                    <SelectItem value="__loading__" disabled>
                      Loading…
                    </SelectItem>
                  ) : hooks.length === 0 && !state.suffix ? (
                    <SelectItem value="__no_hooks__" disabled>
                      No installed plugin declares a plugin hook
                    </SelectItem>
                  ) : (
                    <>
                      {state.suffix &&
                      !hooks.some((h) => h.suffix === state.suffix) ? (
                        <SelectItem value={state.suffix}>
                          <span className="font-mono">{state.suffix}</span>
                        </SelectItem>
                      ) : null}
                      {hooks.map((hook) => (
                        <SelectItem key={hook.suffix} value={hook.suffix}>
                          <span className="font-mono">{hook.suffix}</span>
                        </SelectItem>
                      ))}
                    </>
                  )}
                </SelectContent>
              </Select>
              {hooks?.find((h) => h.suffix === state.suffix)?.description ? (
                <p className="text-xs text-muted-foreground">
                  {hooks.find((h) => h.suffix === state.suffix)?.description}
                </p>
              ) : null}
            </>
          ) : isJob ? (
            <>
              <Label htmlFor="job-type-input" className="text-xs">
                Job type
              </Label>
              <Input
                id="job-type-input"
                value={state.suffix}
                onChange={(e) => onChange({ ...state, suffix: e.target.value })}
                placeholder="e.g. export, migrate, sync"
                className="h-8 text-sm font-mono"
                aria-invalid={jobProblem !== null}
              />
              {jobProblem !== null ? (
                <p className="text-xs text-destructive">{jobProblem}</p>
              ) : (
                <p className="text-xs text-muted-foreground">
                  Must match the type passed to{" "}
                  <code className="bg-muted px-1 rounded font-mono text-xs">
                    jobs.create()
                  </code>{" "}
                  in the queuing script.
                </p>
              )}
            </>
          ) : (
            <>
              <Label htmlFor="action-pick" className="text-xs">
                Action
              </Label>
              <Select
                value={
                  state.source === ACCOUNT_SOURCE
                    ? actionValue(state.kind, state.suffix)
                    : state.kind
                }
                onValueChange={(v) => {
                  const action = actions.find(
                    (a) => actionValue(a.kind, a.suffix) === v,
                  );
                  if (!action) return;
                  onChange({
                    ...withKind(state, action.kind),
                    ...(action.suffix ? { suffix: action.suffix } : {}),
                  });
                }}
                disabled={actions.length <= 1}
              >
                <SelectTrigger id="action-pick" size="sm" className="w-full">
                  <SelectValue placeholder="Choose a source first" />
                </SelectTrigger>
                <SelectContent>
                  {actions.map((a) => (
                    <SelectItem
                      key={actionValue(a.kind, a.suffix)}
                      value={actionValue(a.kind, a.suffix)}
                    >
                      {a.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </>
          )}
        </div>
      </div>

      <div>
        <Label className="text-xs text-muted-foreground">
          Resolved trigger id
        </Label>
        <p className="mt-1 font-mono text-sm">
          {triggerPreview ? (
            <Badge variant="outline">{triggerPreview}</Badge>
          ) : (
            <span className="text-muted-foreground">
              {isJob
                ? "Enter a job type to compose the trigger id."
                : isHook
                  ? "Choose a plugin hook to compose the trigger id."
                  : "Pick a source to compose the trigger id."}
            </span>
          )}
        </p>
      </div>
    </>
  );
}
