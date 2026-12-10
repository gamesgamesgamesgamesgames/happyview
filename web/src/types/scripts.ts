import type { EditedMark } from "./project";

/**
 * Scripting language a script is written for. The set is whatever the
 * installed interpreter plugins declare, which is a runtime fact about one
 * instance — so no literal union can state it, and a saved language the
 * instance cannot run is reported by `Script.runnable` rather than refused
 * by this type.
 */
export type ScriptLanguage = string;

/**
 * One row from the `scripts` table — what the admin API returns.
 *
 * The script's `id` IS its trigger string; the dispatcher resolves
 * scripts directly by id at firing time. Examples:
 *
 *   record.index:com.example.thing       — wildcard for any record event
 *   record.create:com.example.thing      — fires only on create
 *   xrpc.query:com.example.list          — XRPC query handler
 *   xrpc.procedure:com.example.create    — XRPC procedure handler
 *   labeler.apply:app.bsky.feed.post     — label on at://<did>/app.bsky.feed.post/<rkey>
 *   labeler.apply:_actor                 — label on a bare DID
 *
 * Cascade rule (record events ONLY): the dispatcher tries
 * `record.<action>:<nsid>` first, falls back to `record.index:<nsid>`
 * if no specific row exists. No cascade for XRPC or labeler triggers.
 */
export interface Script {
  /** Trigger string; identifies the row. */
  id: string;
  script_type: ScriptLanguage;
  body: string;
  description?: string | null;
  /** `null` for a project script, which has no stored row. */
  created_at: string | null;
  updated_at: string | null;
  /** `"project"` when a file in the instance's project defines this script. */
  layer: "project" | "manual";
  /**
   * Defined by a project file on the instance's own disk, or a compiled
   * module's handler, so it can't be changed here.
   */
  locked: boolean;
  /** For a project script changed here since the last deploy. */
  edited_since_deploy: EditedMark | null;
  /** Project-relative file path, for a project script only. */
  path: string | null;
  /**
   * A dashboard script sits under this project file. It is kept untouched and
   * runs again if the file is removed.
   */
  shadows_stored: boolean;
  /**
   * `false` when this script's own trigger id would be refused if submitted
   * today — the NSID rules tightened after it was created. It still fires and
   * can still be edited, but deleting it is irreversible: it cannot be
   * recreated with the same id.
   */
  recreatable: boolean;
  /**
   * Removed v2 globals (`db`, `Record`, `now`, `params`, …) this script still
   * references as free names. Empty once migrated onto `require("happyview.*")`
   * / `require("internal.*")` — always empty for a JavaScript script, since
   * the codemod only understands Lua. Can instead be `["unparseable"]` when
   * the body does not parse as Lua at all, so migration status can't be read
   * off it.
   */
  needs_migration: string[];
  /**
   * `false` when no installed interpreter claims `script_type`. The script is
   * stored and intact but inert: every trigger it is bound to refuses until
   * the interpreter is installed.
   */
  runnable: boolean;
  /**
   * Set when a compiled module's handler answers this trigger. Such a row
   * comes from the project build and is read-only: it has no body, and it
   * changes only when the module is rebuilt.
   */
  module?: ScriptModuleRow | null;
}

/** A compiled module's handler, which has no body to show or edit. */
export interface ScriptModuleRow {
  /** The `[modules.<name>]` key in happyview.toml. */
  module: string;
  /** The module's crate, relative to the project root. */
  path: string;
  /** The Rust function that handles this trigger; empty when the build did not record it. */
  handler: string;
  /** sha256 of the build HappyView is running. */
  hash: string;
}

/** One construct the codemod could not rewrite mechanically. */
export interface CodemodNote {
  /** Line number in the *original* source the construct sits on. */
  line: number;
  message: string;
}

/** Result of `POST /admin/scripts/{id}/codemod`. */
export interface CodemodResult {
  source: string;
  notes: CodemodNote[];
  /**
   * `false` when the rewrite equals the stored body, so applying would store
   * nothing. Not the same as being on the v3 contract: a script applied with
   * markers left in place reports `false` too.
   */
  changed: boolean;
}

/**
 * Body for `POST /admin/scripts/{id}/codemod`. Omit entirely, or send `{}`,
 * to preview without storing anything.
 */
export interface CodemodRequestBody {
  /**
   * Stores the rewritten body. Previewing needs `scripts:read`; this needs
   * `scripts:manage`, since it writes the row.
   */
  apply?: boolean;
  /**
   * Required alongside `apply` when the rewrite changed the body and still
   * leaves `-- codemod:` markers behind; otherwise the request is refused
   * with 409. Sent only when the operator ticks it, never as `false`, so the
   * server's default refusal holds.
   */
  allow_markers?: boolean;
  /**
   * Text to rewrite in place of the stored body, for an editor holding edits
   * the server has not seen. Preview only: the server refuses it alongside
   * `apply`. No stored script is needed, so it works before the first save;
   * the id in the path then supplies only the script's kind.
   */
  source?: string;
}

/**
 * The 400 `POST /admin/scripts` and `PATCH /admin/scripts/{id}` answer for a
 * Lua body that still references removed v2 globals. `removed_globals` is
 * what identifies it; `error` is the same list as a sentence.
 */
export interface UnmigratedScriptError {
  error: string;
  removed_globals: string[];
}

/** Body for `POST /admin/scripts` (create or replace by `id`). */
export interface UpsertScriptBody {
  id: string;
  /** Defaults to `"lua"` server-side if omitted. */
  script_type?: ScriptLanguage;
  body: string;
  description?: string | null;
}

/**
 * Body for `PATCH /admin/scripts/{id}`. All fields optional. Patching
 * `script_type` requires `body` alongside (server can't validate a
 * stale body against a new language).
 */
export interface PatchScriptBody {
  script_type?: ScriptLanguage;
  body?: string;
  description?: string | null;
}

// ---------------------------------------------------------------------------
// Trigger grammar
// ---------------------------------------------------------------------------

/** Trigger families the dispatcher knows. */
export type TriggerKind =
  | "record.index"
  | "record.create"
  | "record.update"
  | "record.delete"
  | "xrpc.query"
  | "xrpc.procedure"
  | "labeler.apply"
  | "job.run"
  | "identity"
  | "account"
  | "repo"
  | "hook";

/** Display labels for each trigger kind. */
export const TRIGGER_KIND_LABELS: Record<TriggerKind, string> = {
  "record.index": "Record (any action)",
  "record.create": "Record create",
  "record.update": "Record update",
  "record.delete": "Record delete",
  "xrpc.query": "XRPC query",
  "xrpc.procedure": "XRPC procedure",
  "labeler.apply": "Label arrival",
  "job.run": "Job runner",
  identity: "Identity event",
  account: "Account event",
  repo: "Repo sync",
  hook: "Plugin hook",
};

/** Top-level grouping for the Scripts list page. */
export type TriggerFamily =
  "record" | "xrpc" | "labeler" | "job" | "account" | "hook";

export const TRIGGER_FAMILY_LABELS: Record<TriggerFamily, string> = {
  record: "Record events",
  xrpc: "XRPC handlers",
  labeler: "Label arrivals",
  job: "Job runners",
  account: "Identity and account events",
  hook: "Plugin hooks",
};

/** Map a trigger kind to its top-level family. */
export function familyOf(kind: TriggerKind): TriggerFamily {
  if (kind.startsWith("record.")) return "record";
  if (kind.startsWith("xrpc.")) return "xrpc";
  if (kind.startsWith("job.")) return "job";
  if (kind === "identity" || kind === "account" || kind === "repo")
    return "account";
  if (kind === "hook") return "hook";
  return "labeler";
}

/**
 * Split a trigger id into its `(kind, suffix)` parts. Returns `null`
 * if the id doesn't match the trigger grammar — useful for surfacing
 * broken rows in the UI.
 */
export function parseTriggerId(
  id: string,
): { kind: TriggerKind; suffix: string } | null {
  const sep = id.indexOf(":");
  if (sep <= 0 || sep === id.length - 1) return null;
  const prefix = id.slice(0, sep);
  const suffix = id.slice(sep + 1);
  const kind = (
    [
      "record.index",
      "record.create",
      "record.update",
      "record.delete",
      "xrpc.query",
      "xrpc.procedure",
      "labeler.apply",
      "job.run",
      "identity",
      "account",
      "repo",
      "hook",
    ] as const
  ).find((k) => k === prefix);
  if (!kind) return null;
  return { kind, suffix };
}
