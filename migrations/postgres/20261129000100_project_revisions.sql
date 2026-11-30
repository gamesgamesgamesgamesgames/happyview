-- A dashboard edit to a project resource rewrites the deployed bundle and
-- stores it as a new row. `origin` says which kind of row it is: `hpy` for a
-- bundle `hpy happyview deploy` sent, `dashboard` for one an admin edit
-- produced. The newest `hpy` row is the base a drift check compares against.
--
-- `edited` is, on a dashboard row, every resource edited since the base, so
-- the drift survives the older rows being pruned. `plugins` is, on an `hpy`
-- row, the interpreters and libraries installed when it was deployed.
--
-- `parent_id` is the row this one replaced. It is unique, so two writers that
-- read the same current row cannot both store a successor: the second fails
-- and starts again from the first's.
ALTER TABLE happyview_project_deployments ADD COLUMN IF NOT EXISTS origin TEXT NOT NULL DEFAULT 'hpy';
ALTER TABLE happyview_project_deployments ADD COLUMN IF NOT EXISTS edited TEXT;
ALTER TABLE happyview_project_deployments ADD COLUMN IF NOT EXISTS plugins TEXT;
ALTER TABLE happyview_project_deployments ADD COLUMN IF NOT EXISTS parent_id BIGINT;
CREATE UNIQUE INDEX IF NOT EXISTS happyview_project_deployments_parent
    ON happyview_project_deployments (parent_id);
