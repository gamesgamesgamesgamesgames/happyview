"use client";

import {
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useRouter, useSearchParams } from "next/navigation";
import { Wand2 } from "lucide-react";

import { useCurrentUser } from "@/hooks/use-current-user";
import {
  getLexicons,
  getScriptLanguages,
  isUnmigratedRefusal,
  upsertScript,
} from "@/lib/api";
import { withAddedScript } from "@/lib/backfill-hint";
import type { LexiconSummary } from "@/types/lexicons";
import { defaultBodyFor, defaultLanguage } from "@/lib/script-templates";
import type { ScriptLanguage, TriggerKind } from "@/types/scripts";
import { parseTriggerId } from "@/types/scripts";
import { SiteHeader } from "@/components/site-header";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";

import { MigrateScriptDialog } from "../migrate-dialog";
import {
  ACCOUNT_SOURCE,
  HOOK_SOURCE,
  JOB_SOURCE,
  ScriptForm,
  type ScriptFormState,
  composeTriggerId,
  isValidJobType,
  scriptsReturnHref,
  withLanguage,
} from "../script-form";

function NewScriptInner() {
  const { hasPermission } = useCurrentUser();
  const router = useRouter();
  const searchParams = useSearchParams();
  const [state, setState] = useState<ScriptFormState>(() =>
    initialState(searchParams, "lua"),
  );
  // The Lexicon picker is sourced from /admin/lexicons; we render the
  // form even if the call fails (the operator can still pick "Actor"
  // and create a labeler.apply:_actor script).
  const [lexicons, setLexicons] = useState<LexiconSummary[]>([]);
  const [lexiconsLoading, setLexiconsLoading] = useState(true);
  // What the installed interpreters can run. Until it arrives, or if it
  // can't be read, the form offers Lua alone, as it did before there was a
  // choice; the server still refuses a language nothing installed claims.
  const [languages, setLanguages] = useState<ScriptLanguage[]>([]);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [refused, setRefused] = useState(false);
  const returnHref = scriptsReturnHref(searchParams);

  // If the URL changes (e.g. user navigates with new ?id=...), refresh state.
  // The language carries over: it was picked from what is installed, which
  // the URL says nothing about.
  useEffect(() => {
    setState((s) => initialState(searchParams, s.language));
  }, [searchParams]);

  useEffect(() => {
    getLexicons()
      .then(setLexicons)
      .catch(() => setLexicons([]))
      .finally(() => setLexiconsLoading(false));
  }, []);

  useEffect(() => {
    getScriptLanguages()
      .then((installed) => {
        setLanguages(installed);
        // Lua is the starting language only while it is installed.
        setState((s) =>
          installed.length === 0 || installed.includes(s.language)
            ? s
            : withLanguage(s, defaultLanguage(installed)),
        );
      })
      .catch(() => setLanguages([]));
  }, []);

  const isDirty = useMemo(() => {
    return (
      state.suffix !== "" ||
      state.description !== "" ||
      state.body !== defaultBodyFor(state.kind, state.language)
    );
  }, [state]);

  // Set once the script is persisted. The unload guard reads it through a ref
  // rather than state because it has to be current at the moment the browser
  // asks, which is the same tick the save navigates in — a re-render would be
  // too late.
  const savedRef = useRef(false);

  useEffect(() => {
    if (!isDirty) return;
    function onBeforeUnload(e: BeforeUnloadEvent) {
      // The post-save router.push leaves the page for real: `output: "export"`
      // prerenders no payload for the [id] detail route, so the client router
      // falls back to a full page load. Warning about losing work we just
      // saved would be a lie, and answering "Cancel" to it strands the form.
      if (savedRef.current) return;
      e.preventDefault();
      e.returnValue = "";
    }
    window.addEventListener("beforeunload", onBeforeUnload);
    return () => window.removeEventListener("beforeunload", onBeforeUnload);
  }, [isDirty]);

  const canSave =
    !saving &&
    !!state.suffix &&
    !(state.source === JOB_SOURCE && !isValidJobType(state.suffix));

  const handleSave = useCallback(async () => {
    if (!canSave) return;
    setSaving(true);
    setError(null);
    setRefused(false);
    try {
      const id = composeTriggerId(state);
      await upsertScript({
        id,
        script_type: state.language,
        body: state.body,
        description: state.description.trim() || null,
      });
      savedRef.current = true;
      // A record script carries its collection to the page it lands on, which
      // suggests a backfill if records are already here.
      router.push(
        withAddedScript(
          searchParams.has("lexicon")
            ? returnHref
            : `/dashboard/settings/scripts/${encodeURIComponent(id)}`,
          id,
        ),
      );
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
      setRefused(isUnmigratedRefusal(e));
    } finally {
      // Also runs on the success path. The navigation that follows a save is a
      // full page load, and a load can be abandoned — by a prompt the operator
      // cancels, or by a network failure — so leaving the button spinning on
      // the way out strands the form with no way back.
      setSaving(false);
    }
  }, [canSave, state, router, searchParams, returnHref]);

  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
        e.preventDefault();
        handleSave();
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleSave]);

  if (!hasPermission("scripts:manage")) {
    return (
      <>
        <SiteHeader title="New script" backHref={returnHref} />
        <div className="p-4 md:p-6">
          <p className="text-destructive text-sm">
            You don&apos;t have permission to create scripts.
          </p>
        </div>
      </>
    );
  }

  return (
    <>
      <SiteHeader title="New script" backHref={returnHref} />
      <div className="flex flex-col flex-1 min-h-0">
        <div className="flex flex-col flex-1 min-h-0 gap-6 p-4 md:p-6">
          {error && (
            <div className="flex flex-wrap items-center gap-3">
              <p className="text-destructive text-sm">{error}</p>
              {refused && (
                <MigrateScriptDialog
                  scriptId={composeTriggerId(state)}
                  currentBody={state.body}
                  trigger={
                    <Button variant="outline" size="sm">
                      <Wand2 className="size-4" />
                      Migrate this script
                    </Button>
                  }
                  onRewritten={(source) => {
                    setState({ ...state, body: source });
                    setError(null);
                    setRefused(false);
                  }}
                />
              )}
            </div>
          )}
          <ScriptForm
            state={state}
            onChange={setState}
            lexicons={lexicons}
            lexiconsLoading={lexiconsLoading}
            languages={languages}
          />
        </div>
        <footer className="bg-sidebar-accent flex justify-between gap-2 px-4 py-2 md:px-6 md:py-4 rounded-b-md">
          {isDirty ? (
            <AlertDialog>
              <AlertDialogTrigger asChild>
                <Button variant="outline">Cancel</Button>
              </AlertDialogTrigger>
              <AlertDialogContent>
                <AlertDialogHeader>
                  <AlertDialogTitle>Discard changes?</AlertDialogTitle>
                  <AlertDialogDescription>
                    You have unsaved changes that will be lost.
                  </AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                  <AlertDialogCancel>Keep editing</AlertDialogCancel>
                  <AlertDialogAction
                    variant="destructive"
                    onClick={() => router.push(returnHref)}
                  >
                    Discard
                  </AlertDialogAction>
                </AlertDialogFooter>
              </AlertDialogContent>
            </AlertDialog>
          ) : (
            <Button variant="outline" onClick={() => router.push(returnHref)}>
              Cancel
            </Button>
          )}
          <Button onClick={handleSave} disabled={!canSave}>
            {saving ? "Creating..." : "Create script"}
            <kbd className="ml-2 text-xs text-muted-foreground opacity-60 hidden sm:inline">
              ⌘↵
            </kbd>
          </Button>
        </footer>
      </div>
    </>
  );
}

export default function NewScriptPage() {
  return (
    <Suspense
      fallback={
        <SiteHeader title="New script" backHref="/dashboard/settings/scripts" />
      }
    >
      <NewScriptInner />
    </Suspense>
  );
}

function initialState(
  searchParams: URLSearchParams,
  language: ScriptLanguage,
): ScriptFormState {
  // Optional `?id=record.create:<nsid>` pre-fills the form — the lexicon
  // detail page links here with a candidate trigger id.
  const presetId = searchParams.get("id");
  if (presetId) {
    const parsed = parseTriggerId(presetId);
    if (parsed) {
      const isJob = parsed.kind === "job.run";
      const isAccount =
        parsed.kind === "identity" ||
        parsed.kind === "account" ||
        parsed.kind === "repo";
      const isHook = parsed.kind === "hook";
      return {
        kind: parsed.kind,
        suffix: parsed.suffix,
        source: isJob
          ? JOB_SOURCE
          : isAccount
            ? ACCOUNT_SOURCE
            : isHook
              ? HOOK_SOURCE
              : parsed.suffix,
        description: "",
        body: defaultBodyFor(parsed.kind, language),
        language,
      };
    }
  }
  // Fallbacks to a sensible default. Suffix starts empty so the form
  // surfaces the "Pick a source to compose the trigger id" hint.
  const kind =
    (searchParams.get("kind") as TriggerKind | null) ?? "record.index";
  const source = searchParams.get("source") ?? searchParams.get("suffix") ?? "";
  const isJob = kind === "job.run" || source === JOB_SOURCE;
  const resolvedKind: TriggerKind = isJob ? "job.run" : kind;
  return {
    kind: resolvedKind,
    suffix: isJob ? "" : (searchParams.get("suffix") ?? ""),
    source: isJob ? JOB_SOURCE : source,
    description: "",
    body: defaultBodyFor(resolvedKind, language),
    language,
  };
}
