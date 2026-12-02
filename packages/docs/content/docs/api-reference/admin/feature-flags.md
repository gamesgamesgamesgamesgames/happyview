---
title: "Feature Flags"
---

```ts tab="TypeScript" tab-group="language"
const TOKEN = "hv_..."; // your API key
const headers = { Authorization: `Bearer ${TOKEN}` };
```
```js tab="JavaScript" tab-group="language"
const TOKEN = "hv_..."; // your API key
const headers = { Authorization: `Bearer ${TOKEN}` };
```
```rust tab="Rust" tab-group="language"
let token = "hv_..."; // your API key
```
```go tab="Go" tab-group="language"
token := "hv_..." // your API key
```
```sh tab="cURL" tab-group="language"
# All examples assume $TOKEN is an API key (hv_...)
AUTH="Authorization: Bearer $TOKEN"
```

## List feature flags

```
GET /admin/feature-flags
```

Returns all feature flags and their current status: `feature.spaces_enabled`, `feature.spaces_pds_migration` and `feature.space_inspector_enabled`. Flags are stored in the `happyview_instance_settings` table. A flag is on when its stored setting, or its environment variable if none is stored, is `"true"`, ignoring case.

```ts tab="TypeScript" tab-group="language"
interface FeatureFlag {
  key: string;
  name: string;
  description: string;
  enabled: boolean;
  locked: boolean;
}

const response = await fetch("http://127.0.0.1:3000/admin/feature-flags", {
  headers,
});
const data: FeatureFlag[] = await response.json();
```
```js tab="JavaScript" tab-group="language"
const response = await fetch("http://127.0.0.1:3000/admin/feature-flags", {
  headers,
});
const data = await response.json();
```
```rust tab="Rust" tab-group="language"
let client = reqwest::Client::new();
let response = client
    .get("http://127.0.0.1:3000/admin/feature-flags")
    .bearer_auth(token)
    .send()
    .await?;
let data: serde_json::Value = response.json().await?;
```
```go tab="Go" tab-group="language"
req, _ := http.NewRequest("GET", "http://127.0.0.1:3000/admin/feature-flags", nil)
req.Header.Set("Authorization", "Bearer "+token)
resp, err := http.DefaultClient.Do(req)
```
```sh tab="cURL" tab-group="language"
curl http://127.0.0.1:3000/admin/feature-flags -H "$AUTH"
```

**Response**: `200 OK`

```json
[
  {
    "key": "feature.spaces_enabled",
    "name": "atproto spaces",
    "description": "Permissioned data in spaces, with membership and invites.",
    "enabled": false,
    "locked": false
  }
]
```

| Field         | Type    | Description                                  |
| ------------- | ------- | -------------------------------------------- |
| `key`         | string  | Settings key for the flag                    |
| `name`        | string  | Human-readable name                          |
| `description` | string  | What the flag controls                       |
| `enabled`     | boolean | Whether the flag is currently enabled        |
| `locked`      | boolean | Whether the hosting platform fixes the flag, so it can't be changed here |

## Turn a flag on or off

```
PUT /admin/feature-flags/{key}
```

The body is `{ "enabled": true }` or `{ "enabled": false }`. Requires `settings:manage`.

```sh tab="cURL" tab-group="language"
curl -X PUT http://127.0.0.1:3000/admin/feature-flags/feature.spaces_enabled \
  -H "$AUTH" -H "Content-Type: application/json" \
  -d '{"enabled": true}'
```

**Response**: `200 OK`, with the flag in the same shape as the list. `404 Not Found` when the key isn't a flag, `409 Conflict` when the hosting platform fixes it.

A change is recorded in the event log: `feature_flag.enabled` or `feature_flag.disabled` for the spaces flags, and the inspector's own `space_inspector.enabled` or `space_inspector.disabled`. Setting a flag to the value it already has logs nothing.
