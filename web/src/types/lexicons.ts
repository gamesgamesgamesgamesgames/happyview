import type { EditedMark } from "./project";

export interface LexiconSummary {
  id: string;
  revision: number;
  lexicon_type: string;
  backfill: boolean;
  /** `false` when records are not collected from the network. */
  indexed: boolean;
  source: string;
  authority_did: string | null;
  /** The plugin that installed it, while it owns it. */
  plugin_id?: string;
  plugin_dropped_at?: string;
  last_fetched_at: string | null;
  /** `null` for a project lexicon, which has no stored row. */
  created_at: string | null;
  updated_at: string | null;
  /** `"project"` when a file in the instance's project defines this lexicon. */
  layer: "project" | "manual" | "network" | "plugin";
  /** Project-relative file path, for a project lexicon only. */
  path: string | null;
  /** A stored lexicon sits under this project file and answers again if it is removed. */
  shadows_stored: boolean;
  /** Listed in the happyview.toml the instance boots from, which would restore it after a delete. */
  declared: boolean;
  /** Defined by a project file on the instance's own disk, so it can't be changed here. */
  locked: boolean;
  /** For a project lexicon changed here since the last deploy. */
  edited_since_deploy: EditedMark | null;
  token_cost: number | null;
  /** Whether a call to this query or procedure pays its token cost. */
  rate_limited: boolean;
}

export interface LexiconDetail extends LexiconSummary {
  lexicon_json: Record<string, unknown>;
}
