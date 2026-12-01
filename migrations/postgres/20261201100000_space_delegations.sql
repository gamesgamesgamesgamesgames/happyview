-- A space whose authority has moved to another host, with HappyView kept as
-- its managing app. The new host's policy is com.atproto.managedspace.policy
-- naming `managing_app`, and HappyView answers its checkAccess calls from the
-- member list and policy still stored on the space. No row: HappyView hosts
-- the space itself and answers no checkAccess for it.
CREATE TABLE happyview_space_delegations (
    space_id     TEXT PRIMARY KEY REFERENCES happyview_spaces(id) ON DELETE CASCADE,
    host         TEXT NOT NULL,
    managing_app TEXT NOT NULL,
    delegated_at TEXT NOT NULL
);
