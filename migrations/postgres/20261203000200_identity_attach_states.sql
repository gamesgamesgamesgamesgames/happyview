-- An attached account's sign-in started through the admin API: who started
-- it, where the dashboard wants the browser back, and, once the sign-in
-- finishes, the DID that signed in. Confirmed once, within its expiry.
CREATE TABLE happyview_identity_attach_states (
    state         TEXT PRIMARY KEY,
    caller_did    TEXT NOT NULL,
    return_to     TEXT NOT NULL,
    signed_in_did TEXT,
    created_at    TEXT NOT NULL,
    expires_at    TEXT NOT NULL,
    used_at       TEXT
);
CREATE INDEX idx_identity_attach_states_expires ON happyview_identity_attach_states (expires_at);

-- When a PLC operation code was asked of the attached account's PDS and not
-- yet used, so a setup page reloaded meanwhile doesn't ask for another.
ALTER TABLE happyview_service_identity ADD COLUMN plc_code_requested_at TEXT;
