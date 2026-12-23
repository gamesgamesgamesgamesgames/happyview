declare module "happyview:ctx" {
  /** ctx for an XRPC query */
  export interface QueryCtx {
    /** The trigger that ran this script */
    trigger: string;
    /** Whether library calls can act as the caller on their PDS */
    has_pds_auth: boolean;
    /** The script variables */
    env: { [key: string]: string };
    /** The caller's DID */
    caller_did?: string;
    /** The XRPC method's NSID */
    method: string;
  }
  /** ctx for an XRPC procedure */
  export interface ProcedureCtx {
    /** The trigger that ran this script */
    trigger: string;
    /** Whether library calls can act as the caller on their PDS */
    has_pds_auth: boolean;
    /** The script variables */
    env: { [key: string]: string };
    /** The caller's DID */
    caller_did: string;
    /** The XRPC method's NSID */
    method: string;
    /** The query parameters the request carried */
    params: { [key: string]: unknown };
  }
  /** ctx for a record-event script */
  export interface RecordCtx {
    /** The trigger that ran this script */
    trigger: string;
    /** Whether library calls can act as the caller on their PDS */
    has_pds_auth: boolean;
    /** The script variables */
    env: { [key: string]: string };
    /** The record's author */
    caller_did: string;
    /** The record's collection NSID */
    collection: string;
  }
  /** ctx for a job */
  export interface JobCtx {
    /** The trigger that ran this script */
    trigger: string;
    /** The script variables */
    env: { [key: string]: string };
    /** The job this run is */
    job: Job;
  }
  /** The job this run is, and its controls */
  export interface Job {
    /** The job's id */
    id: string;
    /** Save progress, which the dashboard shows */
    progress(data: unknown): void;
    /** Whether the job has been paused or cancelled; stop when it has */
    should_stop(): boolean;
    /** Sleep, from 0 to 3600 seconds */
    wait(seconds: number): Promise<void>;
  }
  /** What a record-event script receives */
  export interface RecordEvent<R = unknown> {
    action: "create" | "update" | "delete";
    /** The record's AT URI */
    uri: string;
    /** The repo the record is in */
    did: string;
    /** The record's collection NSID */
    collection: string;
    /** The record's key */
    rkey: string;
    /** The record body; null for a delete */
    record: R | null;
  }
  /** A blob, as a record holds one */
  export type Blob = {
    $type: "blob";
    ref: CidLink;
    mimeType: string;
    size: number;
  };
  /** A CID link, as a record holds one */
  export type CidLink = {
    $link: string;
  };
}
