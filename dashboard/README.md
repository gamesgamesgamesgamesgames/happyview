# HappyView dashboard

HappyView's admin dashboard, built with Astro on `@happyview/design-system`. HappyView serves it under `/dashboard`.

## Layout

- `src/core`: the screens, their data layer, and the shell pieces. Any dashboard for a HappyView instance builds on these, and the `@happyview/dashboard` package publishes them as source.
- `src/base`: HappyView's own dashboard around core, with its pages, sign-in, first-run setup, About, Telemetry, and the linked-repo invite pages.
- `e2e`: Playwright specs, run against the stack in `docker-compose.e2e.yml`.

## Develop

```sh
bun install
bun run dev
```

Open <http://127.0.0.1:5173/dashboard/lexicons?fixture=normal> to see the screens on fixtures, with no instance. Add `&fresh` for an instance nobody has set up.

Against a real instance, run the dev stack (`docker compose up`): Caddy serves HappyView and this dev server on one origin, so sign-in works as it does in production.

## Build

`bun run build` writes `dist`. Its paths carry a sentinel, `/__HAPPYVIEW_BP__`, which HappyView replaces with its `BASE_PATH` as it serves each file. `cargo build` embeds whatever is in `dist`; the Docker image serves it from `STATIC_DIR`.

## Hosting it somewhere else

A HappyView built without the `embedded-dashboard` feature and without `STATIC_DIR` serves no dashboard. To run the dashboard on its own host instead:

1. Build it for the host's root: `DASHBOARD_BASE=/ bun run build`.
2. Serve `dist`. Each page shape is a `_` shell, and `dist/_redirects` lists which paths go to which shell.
3. Register a public API client on the instance, with the dashboard's origin as its allowed origin, and serve its client metadata document from the dashboard's host. Its redirect URI is `<origin>/callback`, and it asks for `atproto include:dev.happyview.adminFull`.
4. Write `/dashboard.json` next to it: `{ "instanceUrl": "…", "clientKey": "…", "clientId": "<origin>/client-metadata.json" }`.
5. Set `DASHBOARD_URL` on the instance to the dashboard's address, so invite links point there.

## Checks

```sh
bun run typecheck
bun run lint
bun test
bun run e2e   # needs the E2E stack running
```
