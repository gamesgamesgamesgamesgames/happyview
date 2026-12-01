-- When a migration first gave the repo's author's PDS any of the repo: set
-- before anything is sent, and cleared only once the hand-off makes the PDS
-- copy the repo or a cleanup confirms nothing a migration sent is left
-- there. While it is set, the space's revocations go to that PDS too.
ALTER TABLE happyview_space_repo_state ADD COLUMN remote_copy_at TEXT;
