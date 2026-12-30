-- Installed template packages by sha256: the base an upgrade or an
-- uninstall compares the project with.
CREATE TABLE IF NOT EXISTS happyview_template_packages (
    sha256 TEXT PRIMARY KEY,
    package BYTEA NOT NULL,
    stored_at TEXT NOT NULL
);
