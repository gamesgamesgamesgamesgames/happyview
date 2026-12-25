declare module "happyview:lexicons/com.example.feed.getPosts" {
  /** List posts */
  export type Params = {
    actor: string;
    cursor?: string;
    limit?: number;
  };
  /** List posts */
  export type Output = {
    cursor?: string;
    posts: import("happyview:lexicons/com.example.feed.post").Record[];
  };
}
