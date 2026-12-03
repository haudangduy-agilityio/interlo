//! The webview security settings: CSP, and one explicit permission per command.

// Test helpers outside #[test] functions may unwrap and expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use interlo_desktop::commands::meeting::START_COMMAND;
use serde_json::Value;

fn read(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn json(relative: &str) -> Value {
    serde_json::from_str(&read(relative)).unwrap()
}

/// A source file without its comments, so that a guard cannot be met by code
/// that is commented out. Line breaks stay.
fn read_code(relative: &str) -> String {
    let source = read(relative);
    let mut rest = source.chars().peekable();
    let mut code = String::new();
    let (mut in_string, mut depth) = (false, 0_u32);
    while let Some(c) = rest.next() {
        let next = rest.peek().copied();
        if depth > 0 {
            if c == '*' && next == Some('/') {
                rest.next();
                depth -= 1;
            } else if c == '/' && next == Some('*') {
                rest.next();
                depth += 1;
            }
        } else if in_string {
            code.push(c);
            if c == '\\' {
                code.extend(rest.next());
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '/' && next == Some('*') {
            rest.next();
            depth = 1;
        } else if c == '/' && next == Some('/') {
            while rest.peek().is_some_and(|&c| c != '\n') {
                rest.next();
            }
        } else {
            in_string = c == '"';
            code.push(c);
        }
    }
    code
}

/// The code of a source file on one line.
fn code_words(relative: &str) -> String {
    read_code(relative)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Command names listed in `generate_handler!` in `src/lib.rs`.
fn handler_commands() -> BTreeSet<String> {
    let lib = read_code("src/lib.rs");
    let body = lib
        .split("generate_handler![")
        .nth(1)
        .expect("generate_handler! in lib.rs")
        .split(']')
        .next()
        .unwrap();
    body.split(',')
        .filter_map(|entry| entry.trim().rsplit("::").next())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// Command names in the `COMMANDS` list of `build.rs`.
fn manifest_commands() -> BTreeSet<String> {
    let build = read("build.rs");
    let body = build
        .split("COMMANDS: &[&str] = &[")
        .nth(1)
        .expect("COMMANDS list in build.rs")
        .split("];")
        .next()
        .unwrap();
    body.split(',')
        .map(|entry| entry.trim().trim_matches('"').to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

#[test]
fn csp_locks_down_base_uri_forms_objects_and_framing() {
    let config = json("tauri.conf.json");
    let csp = config["app"]["security"]["csp"].as_str().unwrap();
    let directives: BTreeSet<&str> = csp.split(';').map(str::trim).collect();
    for required in [
        "default-src 'self'",
        "base-uri 'none'",
        "form-action 'none'",
        "object-src 'none'",
        "frame-ancestors 'none'",
    ] {
        assert!(
            directives.contains(required),
            "CSP lacks `{required}`: {csp}"
        );
    }
}

#[test]
fn every_command_in_the_handler_is_in_the_app_manifest() {
    let handler = handler_commands();
    assert_eq!(handler.len(), 14, "{handler:?}");
    assert_eq!(handler, manifest_commands());
}

#[test]
fn the_command_that_marks_a_start_is_the_start_command() {
    assert_eq!(START_COMMAND, "start_meeting");
    assert!(manifest_commands().contains(START_COMMAND));
}

/// No test sends a request through the framework, so the source is read: the
/// handler notes the page of a start request before the command gets it. Without
/// that note every start after the first page load is refused.
#[test]
fn the_command_handler_notes_a_start_before_it_runs_the_command() {
    let lib = code_words("src/lib.rs");
    let (_, handler) = lib
        .split_once(".invoke_handler(|invoke| { ")
        .expect("the command handler in lib.rs");
    assert!(
        handler.starts_with(
            "#[cfg(not(feature = \"demo-data\"))] \
             commands::meeting::mark_start_request(&invoke); let handler"
        ),
        "the handler notes the request first: {handler}"
    );
    assert!(handler.contains("]; handler(invoke) })"), "{handler}");

    let meeting = code_words("src/commands/meeting.rs");
    let (_, note) = meeting
        .split_once("fn mark_start_request(invoke: &Invoke) {")
        .expect("the function that notes a request");
    let (note, _) = note
        .split_once("pub struct StartPage")
        .expect("the end of that function");
    assert!(
        note.starts_with(" if invoke.message.command() != START_COMMAND { return; }"),
        "only the start command is noted: {note}"
    );
    assert_eq!(
        note.matches("session.start_requested();").count(),
        1,
        "{note}"
    );
}

/// The framework reads the arguments in order and stops at the first one it
/// refuses, so the page must be first: a noted request is then always read.
/// The reading must give the page that it takes, not a page of its own.
#[test]
fn the_start_command_reads_the_page_before_its_other_arguments() {
    let source = read_code("src/commands/meeting.rs");
    let (_, command) = source
        .split_once(
            "#[cfg(not(feature = \"demo-data\"))]\n#[tauri::command]\npub async fn start_meeting<R: tauri::Runtime>(",
        )
        .expect("the start command of the default build");
    let first = command.split([',', ')']).next().unwrap_or_default().trim();
    assert!(first.ends_with(": StartPage"), "first parameter: {first}");

    let (_, reading) = source
        .split_once("for StartPage {")
        .expect("StartPage reads a command argument");
    let (reading, _) = reading
        .split_once("\n}\n")
        .expect("the end of that reading");
    assert_eq!(
        reading.matches("take_requested_page").count(),
        1,
        "{reading}"
    );
    assert!(
        reading
            .trim_end()
            .ends_with("Ok(Self(session.take_requested_page()))\n    }"),
        "the page of the request is the page given: {reading}"
    );
}

/// No test loads a real page, so the source is read: the default build reports
/// the load as a replaced page. A plain stop would end a session but let a start
/// of the old page run.
#[test]
fn a_load_of_the_main_page_reaches_the_session_as_a_replaced_page() {
    let words = code_words("src/navigation.rs");
    assert!(
        words.contains(
            "on_main_page_load(webview.label(), payload.event(), || { \
             #[cfg(not(feature = \"demo-data\"))] \
             app.state::<Session>().page_replaced(app);"
        ),
        "the default build reports a replaced page: {words}"
    );
}

#[test]
fn main_window_is_granted_exactly_the_app_commands_core_defaults_and_window_show() {
    let capability = json("capabilities/default.json");
    assert_eq!(capability["windows"], serde_json::json!(["main"]));
    let granted: BTreeSet<String> = capability["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect();
    let mut expected: BTreeSet<String> = manifest_commands()
        .iter()
        .map(|c| format!("allow-{}", c.replace('_', "-")))
        .collect();
    expected.insert("core:default".to_string());
    // The page shows the window that starts hidden (src/first_paint.rs); nothing else about windows.
    expected.insert("core:window:allow-show".to_string());
    assert_eq!(granted, expected);
}

#[test]
fn the_main_window_is_granted_no_dialog_permission() {
    // The dialog plugin serves the native confirmation from Rust only (ADR 0006).
    // Any `dialog:` permission would let the webview open a dialog or read a path.
    let capability = json("capabilities/default.json");
    for permission in capability["permissions"].as_array().unwrap() {
        let name = permission.as_str().unwrap();
        assert!(
            !name.starts_with("dialog:"),
            "the main window holds `{name}`"
        );
    }
    let build = read("build.rs");
    assert!(!build.contains("dialog"), "build.rs names a dialog command");
}

/// The CSP as a map: directive name to its source list, in lowercase.
fn csp_directives() -> std::collections::BTreeMap<String, Vec<String>> {
    let config = json("tauri.conf.json");
    let csp = config["app"]["security"]["csp"].as_str().unwrap();
    csp.split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(|d| {
            let mut parts = d.split_whitespace();
            let name = parts.next().unwrap().to_ascii_lowercase();
            (name, parts.map(str::to_string).collect())
        })
        .collect()
}

#[test]
fn csp_never_allows_eval_and_never_allows_inline_script() {
    let directives = csp_directives();
    for (name, sources) in &directives {
        assert!(
            !sources.iter().any(|s| s == "'unsafe-eval'"),
            "`{name}` allows 'unsafe-eval'"
        );
    }
    // With no script-src, the browser falls back to default-src for scripts.
    let script_sources = directives
        .get("script-src")
        .or_else(|| directives.get("default-src"))
        .expect("script-src or default-src");
    assert!(
        !script_sources.iter().any(|s| s == "'unsafe-inline'"),
        "script sources allow 'unsafe-inline': {script_sources:?}"
    );
    assert!(
        !script_sources
            .iter()
            .any(|s| s == "*" || s == "data:" || s == "blob:"),
        "script sources are wider than the app origin: {script_sources:?}"
    );
}

/// True when a UI source file or `index.html` writes an inline style in markup.
fn ui_has_inline_style() -> bool {
    fn visit(dir: &std::path::Path, found: &mut bool) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let is_source = name.ends_with(".ts") || name.ends_with(".tsx");
            if !is_source || name.contains(".test.") {
                continue;
            }
            if fs::read_to_string(&path).unwrap().contains("style=") {
                *found = true;
            }
        }
    }
    let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ui");
    let mut found = false;
    visit(&ui.join("src"), &mut found);
    let html = fs::read_to_string(ui.join("index.html")).unwrap();
    found || html.contains("<style") || html.contains("style=")
}

#[test]
fn csp_keeps_unsafe_inline_for_styles_only_while_the_ui_writes_inline_styles() {
    // A ratchet: `'unsafe-inline'` in style-src is allowed only while a UI file
    // writes `style=` in markup. Today none does (`DownloadProgress.tsx` sets the
    // bar width through the element's style object), so the CSP must not allow it.
    // A new `style=` fails this test; set the value from script or use a class.
    let directives = csp_directives();
    let styles = directives.get("style-src").expect("style-src");
    let allows_inline = styles.iter().any(|s| s == "'unsafe-inline'");
    assert_eq!(
        allows_inline,
        ui_has_inline_style(),
        "style-src {styles:?} and the UI's inline styles disagree"
    );
}

#[test]
fn the_global_tauri_bridge_is_off_and_the_ui_uses_the_package() {
    // The UI calls commands and listens to events through the @tauri-apps/api
    // package (apps/ui/src/ipc/tauriTransport.ts), which needs only the internals
    // the shell always injects. With the global API off, a script in the page has
    // no `window.__TAURI__` name to reach for. The per-command grants in
    // `capabilities/` and the CSP script rules above stay the controls.
    let config = json("tauri.conf.json");
    assert_eq!(config["app"]["withGlobalTauri"], Value::Bool(false));
}

/// The main window starts hidden so the owner never sees the empty native window colour.
/// The page shows it (`core:window:allow-show`); `src/first_paint.rs` is the fallback.
#[test]
fn main_window_starts_hidden_and_is_the_only_window() {
    let config = json("tauri.conf.json");
    let windows = config["app"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1, "{windows:?}");
    assert_eq!(windows[0]["label"], "main");
    assert_eq!(windows[0]["visible"], Value::Bool(false), "{}", windows[0]);
}
