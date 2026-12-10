-- Schedules declared in happyview.toml's [jobs] (HAP-187).
--
-- `project_spec` holds the [jobs] entry a schedule was last synced from, as
-- JSON. It is NULL for a schedule made through the admin API. Project mode
-- creates, updates and deletes only rows that have one, and compares it with
-- the file to tell an unchanged entry from a changed one, so a deploy that
-- leaves an entry alone keeps its next run and any pause an operator set.
ALTER TABLE happyview_job_schedules ADD COLUMN project_spec TEXT;
