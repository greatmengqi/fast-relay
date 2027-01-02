#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use relay_proto::export_typescript;

fn collect_ts_files(dir: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let entries = fs::read_dir(dir).expect("read generated directory");
    for entry in entries {
        let entry = entry.expect("read generated entry");
        let path: PathBuf = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            path.is_file(),
            "unexpected nested entry in generated dir: {name}"
        );
        let content = fs::read_to_string(&path).expect("read generated file");
        files.insert(name, content);
    }
    files
}

#[test]
fn checked_in_typescript_bindings_match_rust_export() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fresh_dir = temp.path().join("generated");
    export_typescript(&fresh_dir).expect("export bindings to temp dir");

    let checked_in_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../console-web/src/generated")
        .canonicalize()
        .expect("checked-in console-web/src/generated must exist");

    let fresh = collect_ts_files(&fresh_dir);
    let checked_in = collect_ts_files(&checked_in_dir);

    let fresh_names: Vec<&String> = fresh.keys().collect();
    let checked_in_names: Vec<&String> = checked_in.keys().collect();
    assert_eq!(
        fresh_names, checked_in_names,
        "generated TypeScript file set drifted; run `just generate-ts`"
    );

    for (name, expected) in &fresh {
        let actual = checked_in.get(name).expect("checked-in file exists");
        assert_eq!(
            actual, expected,
            "generated TypeScript drifted in {name}; run `just generate-ts`"
        );
    }
    assert!(
        checked_in
            .get("index.ts")
            .is_some_and(|content| content.starts_with("// GENERATED CODE! DO NOT MODIFY BY HAND!")),
        "index.ts must carry the generated-file header"
    );
}
