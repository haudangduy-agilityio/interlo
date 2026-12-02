//! The first-version build: the commands of the first version are granted and
//! registered, and no Cargo feature is on by default (M1-13, M1-22).

// Test helpers outside #[test] functions may unwrap and expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

/// The commands that M1-13 owns, as the webview calls them.
const TICKET_COMMANDS: [&str; 8] = [
    "check_setup",
    "list_models",
    "download_model",
    "cancel_model_download",
    "start_meeting",
    "stop_meeting",
    "set_mute",
    "list_meetings",
];

/// Cargo features of the desktop app. A new one is added here on purpose.
const FEATURES: [&str; 2] = ["demo-data", "dev-models"];

fn read(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn commands_are_registered_everywhere() {
    let capability = read("capabilities/default.json");
    let build = read("build.rs");
    let lib = read("src/lib.rs");
    for name in TICKET_COMMANDS {
        let permission = format!("\"allow-{}\"", name.replace('_', "-"));
        assert!(capability.contains(&permission), "{name}: capability file");
        assert!(build.contains(&format!("\"{name}\"")), "{name}: build.rs");
        assert!(
            lib.split("generate_handler![")
                .nth(1)
                .is_some_and(|handler| handler.contains(&format!("::{name},"))),
            "{name}: invoke_handler in lib.rs"
        );
    }
}

/// The names in the `[features]` table of a manifest, in file order.
fn feature_names(manifest: &str) -> Vec<String> {
    let table = manifest
        .split("[features]")
        .nth(1)
        .expect("a [features] table")
        .split("\n[")
        .next()
        .unwrap();
    table
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(name, _)| name.trim().to_string())
        .collect()
}

#[test]
fn no_feature_is_on_by_default() {
    let names = feature_names(&read("Cargo.toml"));
    assert!(!names.iter().any(|name| name == "default"), "{names:?}");
    let mut wanted: Vec<String> = FEATURES.iter().map(ToString::to_string).collect();
    let mut found = names;
    wanted.sort();
    found.sort();
    assert_eq!(
        found, wanted,
        "a new feature is added to FEATURES on purpose"
    );
}

#[test]
fn the_feature_reader_sees_a_default_feature_and_a_new_one() {
    let manifest = "[features]\n# note\ndefault = [\"demo-data\"]\ndemo-data = []\nextra = []\n\n[dependencies]\nx = 1\n";
    assert_eq!(feature_names(manifest), ["default", "demo-data", "extra"]);
}
