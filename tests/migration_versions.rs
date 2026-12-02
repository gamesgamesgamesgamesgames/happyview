//! Every migration has a version of its own in each backend: two files that
//! share one make the migrator refuse to run.

use std::collections::BTreeMap;

fn versions(backend: &str) -> BTreeMap<String, Vec<String>> {
    let dir = format!("{}/migrations/{backend}", env!("CARGO_MANIFEST_DIR"));
    let mut by_version: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{dir}: {e}")) {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if !name.ends_with(".sql") {
            continue;
        }
        let version = name.split('_').next().unwrap_or_default().to_string();
        by_version.entry(version).or_default().push(name);
    }
    by_version
}

#[test]
fn no_two_migrations_share_a_version() {
    for backend in ["sqlite", "postgres"] {
        let shared: Vec<String> = versions(backend)
            .into_iter()
            .filter(|(_, files)| files.len() > 1)
            .map(|(version, files)| format!("{backend} {version}: {}", files.join(", ")))
            .collect();
        assert!(
            shared.is_empty(),
            "migrations sharing a version:\n{}",
            shared.join("\n")
        );
    }
}
