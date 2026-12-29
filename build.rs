// `sqlx::migrate!` embeds the migration directories at compile time, and cargo
// does not otherwise notice a file added to them. `rust-embed` does the same
// with the fetched dashboard.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=dashboard/package");
    if std::env::var_os("CARGO_FEATURE_EMBEDDED_DASHBOARD").is_some()
        && !std::path::Path::new("dashboard/package/dist/embedded/index.html").exists()
    {
        println!(
            "cargo:warning=no dashboard to embed; fetch it with `bash scripts/fetch-dashboard.sh`"
        );
    }
}
