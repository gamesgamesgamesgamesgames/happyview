declare module "happyview:lexicons/com.example.feed.post" {
  /** A post */
  export type Record = {
    createdAt: string;
    langs?: string[] | null;
    /** The post's text */
    text: string;
    visibility?: "public" | "private";
  };
  /** What a record-event script for this collection receives */
  export type Event = import("happyview:ctx").RecordEvent<Record>;
}
