/** Read the index */
declare module "happyview.db" {
  /** An indexed record */
  export type Envelope = {
    uri: string;
    cid?: string | null;
    record: unknown;
  };
  /**
   * One record by URI
   * @param uri AT URI
   */
  export function get(uri: string): Promise<Envelope | null>;
  export interface recordsChain {
    where(field: string, op: "=" | "!=" | "<" | ">" | "like", value: unknown): recordsChain;
    sort(field: string, direction?: "asc" | "desc"): recordsChain;
    limit(n: number | undefined): recordsChain;
    run(): Promise<{ records: Envelope[]; cursor?: string | null }>;
  }
  /**
   * The records in a collection
   * @param collection NSID
   */
  export function records(collection: string): recordsChain;
}
