//! A guard, not a feature: this workspace must never change what Windows does
//! with power or with devices. If one of these names ever appears under
//! `crates/*/src`, the machine's behaviour was changed behind the owner's back.

use std::fs;
use std::path::Path;

const FORBIDDEN: [&str; 5] = [
    "PowerSetActiveScheme",
    "PowerSetActiveOverlay",
    "PowerWriteACValueIndex",
    "PowerWriteDCValueIndex",
    "CM_Disable_DevNode",
];

#[test]
fn the_workspace_never_touches_the_power_plan_or_a_device_state() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("winbattery-core sits inside crates")
        .to_path_buf();
    let mut hits = Vec::new();
    for entry in fs::read_dir(&crates).expect("read crates") {
        let src = entry.expect("entry").path().join("src");
        if src.is_dir() {
            scan(&src, &mut hits);
        }
    }
    assert!(
        hits.is_empty(),
        "power plan or device state touched: {hits:?}"
    );
}

fn scan(dir: &Path, hits: &mut Vec<String>) {
    for entry in fs::read_dir(dir).expect("read source directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            scan(&path, hits);
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read source file");
        for needle in FORBIDDEN {
            if text.contains(needle) {
                hits.push(format!("{}: {needle}", path.display()));
            }
        }
    }
}
