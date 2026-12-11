-- Cached XRPC queries (HAP-172). A row with project_spec is owned by
-- happyview.toml's [caches].
CREATE TABLE happyview_xrpc_cache_config (
    nsid            TEXT PRIMARY KEY,
    ttl_secs        BIGINT NOT NULL,
    warm            INTEGER NOT NULL DEFAULT 0,
    max_stale_secs  BIGINT NOT NULL,
    max_keys        BIGINT,
    max_body_bytes  BIGINT NOT NULL,
    idle_secs       BIGINT NOT NULL,
    project_spec    TEXT,
    created_by      TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

-- Times are epoch milliseconds. refresh_lease_until is taken with a
-- compare-and-set, so instances sharing a database start one refresh per lease.
CREATE TABLE happyview_xrpc_cache (
    nsid                  TEXT NOT NULL REFERENCES happyview_xrpc_cache_config (nsid) ON DELETE CASCADE,
    params_key            TEXT NOT NULL,
    params                TEXT NOT NULL,
    body                  BYTEA NOT NULL,
    content_type          TEXT NOT NULL,
    generated_at          BIGINT NOT NULL,
    last_read_at          BIGINT NOT NULL,
    refresh_lease_until   BIGINT,
    refresh_requested_at  BIGINT,
    last_error            TEXT,
    last_error_at         BIGINT,
    PRIMARY KEY (nsid, params_key)
);

CREATE INDEX idx_happyview_xrpc_cache_read
    ON happyview_xrpc_cache (nsid, last_read_at);
