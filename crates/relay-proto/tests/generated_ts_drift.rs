#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use relay_proto::{GENERATED_HEADER, export_typescript};

fn read_ts_files(dir: &Path) -> BTreeMap<String, String> {
    fs::read_dir(dir)
        .expect("read generated directory")
        .map(|entry| {
            let entry = entry.expect("read generated entry");
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(entry.path().is_file(), "unexpected nested entry {name}");
            (
                name,
                fs::read_to_string(entry.path()).expect("read generated file"),
            )
        })
        .collect()
}

#[test]
fn checked_in_typescript_bindings_match_rust_export() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fresh_dir = temp.path().join("generated");
    export_typescript(&fresh_dir).expect("export bindings");
    let checked_in_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../console-web/src/generated")
        .canonicalize()
        .expect("checked-in console-web/src/generated must exist");

    let fresh = read_ts_files(&fresh_dir);
    let checked_in = read_ts_files(&checked_in_dir);
    assert_eq!(
        fresh.keys().collect::<Vec<_>>(),
        checked_in.keys().collect::<Vec<_>>(),
        "generated TypeScript file set drifted; run `just generate-ts`"
    );
    for (name, expected) in &fresh {
        assert!(
            expected.starts_with(GENERATED_HEADER),
            "{name} lacks the generated header"
        );
        assert_eq!(
            &checked_in[name], expected,
            "{name} drifted; run `just generate-ts`"
        );
    }
    assert!(fresh.contains_key("index.ts"));
}

#[test]
fn export_is_deterministic_and_covers_the_console_types() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (a, b) = (temp.path().join("a"), temp.path().join("b"));
    export_typescript(&a).expect("first export");
    export_typescript(&b).expect("second export");
    let first = read_ts_files(&a);
    assert_eq!(first, read_ts_files(&b));
    for name in [
        "AdminStatusResponse",
        "CellView",
        "RouteView",
        "LeaseView",
        "TokenScope",
    ] {
        assert!(
            first.contains_key(&format!("{name}.ts")),
            "{name} not exported"
        );
        assert!(first["index.ts"].contains(&format!("{{ {name} }}")));
    }
    let scope = &first["TokenScope.ts"];
    assert!(scope.contains("\"kind\": \"host_assigned\"") && scope.contains("route_epoch: number"));
}
