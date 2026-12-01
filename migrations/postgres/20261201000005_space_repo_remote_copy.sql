-- When a migration first gave the repo's author's PDS any of the repo: set
-- before anything is sent, and cleared only once the hand-off makes the PDS
-- copy the repo or a cleanup confirms nothing a migration sent is left
-- there. While it is set, the space's revocations go to that PDS too.
ALTER TABLE happyview_space_repo_state ADD COLUMN remote_copy_at TEXT;

-- Repos a migration may already have given data: being moved now, or with
-- records listed as sent. A run that failed before the migration ledger
-- existed may have left records on a PDS that nothing here recorded; those
-- repos can't be found now, and stay unmarked.
UPDATE happyview_space_repo_state SET remote_copy_at = updated_at
WHERE remote_copy_at IS NULL
  AND (host_mode = 'migrating'
       OR EXISTS (SELECT 1 FROM happyview_space_migration_sent l
                  WHERE l.space_id = happyview_space_repo_state.space_id
                    AND l.author_did = happyview_space_repo_state.author_did));
