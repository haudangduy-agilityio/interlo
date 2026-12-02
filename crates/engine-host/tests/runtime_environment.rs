//! Guard for the one model runtime environment of the process (D-76): telemetry
//! stays off and no second place builds the environment. A built environment
//! cannot be asked for the setting, so these tests read the sources of the
//! workspace members. They need no model and no network.

use std::io;
use std::path::PathBuf;

/// The one file that may build the environment, from the workspace root.
const HOME: &str = "crates/engine-host/src/onnx_vad.rs";
/// The one manifest that may declare the runtime crate.
const OWNER_MANIFEST: &str = "crates/engine-host/Cargo.toml";
/// The crates that give access to the runtime.
const RUNTIME_CRATES: [&str; 2] = ["ort", "ort-sys"];
/// Signs that are reported by themselves, with the name to report. Inside `use`,
/// the tree check owns the `ort` paths.
const BUILDER_PATHS: [(&str, &[&str]); 8] = [
    ("ort::init", &["ort", "::", "init"]),
    ("ort::init_from", &["ort", "::", "init_from"]),
    ("ort::test_util", &["ort", "::", "test_util"]),
    ("environment::init", &["environment", "::", "init"]),
    (
        "environment::init_from",
        &["environment", "::", "init_from"],
    ),
    ("extern crate ort", &["extern", "crate", "ort"]),
    ("extern crate ort_sys", &["extern", "crate", "ort_sys"]),
    ("EnvironmentBuilder", &["EnvironmentBuilder"]),
];

/// The call that `shared_environment` must make, with nothing between its parts.
const REQUIRED_CALL: &str = "ort::init().with_telemetry(false).build()";

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Index after the block comment that starts at `start`. Block comments nest.
fn end_of_block_comment(chars: &[char], start: usize) -> usize {
    let (mut depth, mut i) = (0_usize, start);
    while i < chars.len() {
        if chars[i..].starts_with(&['/', '*']) {
            depth += 1;
            i += 2;
        } else if chars[i..].starts_with(&['*', '/']) {
            depth -= 1;
            i += 2;
            if depth == 0 {
                break;
            }
        } else {
            i += 1;
        }
    }
    i
}

/// Index after the string or character literal that starts at `start`, or `None`
/// when none starts there. A lifetime is not a literal.
fn end_of_literal(chars: &[char], start: usize) -> Option<usize> {
    let at = |i: usize| chars.get(i).copied();
    match at(start)? {
        '"' => {
            let mut i = start + 1;
            while let Some(c) = at(i) {
                match c {
                    '\\' => i += 2,
                    '"' => return Some(i + 1),
                    _ => i += 1,
                }
            }
            Some(chars.len())
        }
        'r' => {
            // `r"` and `r#"`, also after a `b` or `c` prefix. In code that
            // compiles, no name ends right before a quote.
            let hashes = chars[start + 1..].iter().take_while(|c| **c == '#').count();
            let open = start + 1 + hashes;
            if at(open) != Some('"') {
                return None;
            }
            let end = (open + 1..chars.len())
                .find(|&i| chars[i] == '"' && (1..=hashes).all(|n| at(i + n) == Some('#')));
            Some(end.map_or(chars.len(), |i| i + 1 + hashes))
        }
        '\'' if at(start + 1) == Some('\\') => (start + 3..chars.len())
            .find(|&i| chars[i] == '\'')
            .map(|i| i + 1),
        '\'' if at(start + 2) == Some('\'') => Some(start + 3),
        _ => None,
    }
}

/// `source` without comments and with every literal emptied, so that a call in a
/// comment or in a sample text does not count.
fn code_only(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut code = String::with_capacity(source.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i..].starts_with(&['/', '/']) {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if chars[i..].starts_with(&['/', '*']) {
            i = end_of_block_comment(&chars, i);
            code.push(' ');
        } else if let Some(end) = end_of_literal(&chars, i) {
            code.push_str("\"\"");
            i = end;
        } else {
            code.push(chars[i]);
            i += 1;
        }
    }
    code
}

/// The braces and what they hold of the first function that `signature` starts.
fn function_body<'a>(code: &'a str, signature: &str) -> Option<&'a str> {
    let after = &code[code.find(signature)? + signature.len()..];
    let body = &after[after.find('{')?..];
    let mut depth = 0_usize;
    for (i, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&body[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Ok when `shared_environment` holds one builder call, and it is `REQUIRED_CALL`.
/// Signs are compared, so a name that only ends like the crate does not count.
fn check_setting(source: &str) -> Result<(), String> {
    let code = code_only(source);
    let body = tokens(function_body(&code, "fn shared_environment(").unwrap_or_default());
    let builder = ["ort", "::", "init"];
    let calls: Vec<usize> = (0..body.len())
        .filter(|&i| body[i..].starts_with(&builder))
        .collect();
    match calls[..] {
        [at] if at > 0
            && body[at - 1] != "::"
            && body[at..].starts_with(&tokens(REQUIRED_CALL)) =>
        {
            Ok(())
        }
        _ => Err(format!(
            "shared_environment must build the environment with `{REQUIRED_CALL}` and nothing else"
        )),
    }
}

/// The words and signs of `code`; `::` is one sign.
fn tokens(code: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut rest = code.trim_start();
    while let Some(first) = rest.chars().next() {
        // `r#init` names the same thing as `init`.
        if let Some(name) = rest
            .strip_prefix("r#")
            .filter(|n| n.starts_with(is_name_char))
        {
            rest = name;
            continue;
        }
        let length = if is_name_char(first) {
            rest.find(|c| !is_name_char(c)).unwrap_or(rest.len())
        } else if rest.starts_with("::") {
            2
        } else {
            first.len_utf8()
        };
        tokens.push(&rest[..length]);
        rest = rest[length..].trim_start();
    }
    tokens
}

/// Adds each path of a `use` tree to `paths`, after `prefix`, with whether the
/// path gets a new name. `tree` holds the signs between `use` and `;`.
fn use_paths<'a>(tree: &[&'a str], prefix: &[&'a str], paths: &mut Vec<(Vec<&'a str>, bool)>) {
    let mut depth = 0_i32;
    let items = tree.split(|sign| {
        match *sign {
            "{" => depth += 1,
            "}" => depth -= 1,
            _ => {}
        }
        *sign == "," && depth == 0
    });
    for item in items.filter(|item| !item.is_empty()) {
        let open = item.iter().position(|sign| *sign == "{");
        let renamed = item.iter().position(|sign| *sign == "as");
        let end = open.or(renamed).unwrap_or(item.len());
        let mut path = prefix.to_vec();
        path.extend(item[..end].iter().filter(|sign| **sign != "::"));
        match open {
            Some(open) => {
                let close = item.iter().rposition(|sign| *sign == "}");
                use_paths(&item[open + 1..close.unwrap_or(item.len())], &path, paths);
            }
            None => paths.push((path, renamed.is_some())),
        }
    }
}

/// Whether the `use` sign at `at` has a visibility: `pub`, or `pub` and a
/// parenthesised restriction such as `pub(crate)` or `pub(in crate::wiring)`.
fn is_public(signs: &[&str], at: usize) -> bool {
    match at.checked_sub(1).map(|before| signs[before]) {
        Some("pub") => true,
        Some(")") => {
            let (mut depth, mut i) = (0_usize, at - 1);
            loop {
                match signs[i] {
                    ")" => depth += 1,
                    "(" => depth -= 1,
                    _ => {}
                }
                if depth == 0 || i == 0 {
                    break;
                }
                i -= 1;
            }
            i > 0 && signs[i - 1] == "pub"
        }
        _ => false,
    }
}

/// What a `use` of the runtime crate must not do: import a way to build the
/// environment, give the crate or its `environment` module another name, make
/// the crate public to other modules, or bring the crate itself into a module.
fn use_reports(statement: &[&str], public: bool) -> Vec<String> {
    let mut paths = Vec::new();
    use_paths(statement, &[], &mut paths);
    let mut reports = Vec::new();
    for (path, renamed) in paths {
        let Some(&krate @ ("ort" | "ort_sys")) = path.first() else {
            continue;
        };
        if public {
            reports.push(format!("re-export of {krate}"));
        }
        // `use ::ort;` lets a child module write `use crate::ort::init;`, which
        // no path check here resolves.
        if !renamed && path.iter().all(|name| *name == "self" || *name == krate) {
            reports.push(format!("{krate} by name"));
        }
        for name in &path[1..] {
            if matches!(*name, "init" | "init_from" | "test_util" | "*") {
                reports.push(format!("use of {name}"));
            }
        }
        // `self` stands for the segment before it.
        let target = path.iter().rev().find(|name| **name != "self");
        if let Some(&name @ ("ort" | "ort_sys" | "environment")) = target.filter(|_| renamed) {
            reports.push(format!("new name for {name}"));
        }
    }
    reports
}

/// Every way that `source` names to build a runtime environment.
fn builder_reports(source: &str) -> Vec<String> {
    let code = code_only(source);
    let signs = tokens(&code);
    let mut reports = Vec::new();
    // Inside a `use` statement the tree, not the neighbouring signs, says which
    // crate a name belongs to.
    let mut use_end = 0;
    for i in 0..signs.len() {
        let rest = &signs[i..];
        // `impl Trait + use<>` is a bound, not a statement.
        if signs[i] == "use" && signs.get(i + 1) != Some(&"<") {
            let length = rest.iter().position(|sign| *sign == ";");
            let length = length.unwrap_or(rest.len());
            use_end = i + length;
            reports.extend(use_reports(&rest[1..length], is_public(&signs, i)));
        }
        for (name, path) in BUILDER_PATHS {
            if rest.starts_with(path) && !(path[0] == "ort" && i < use_end) {
                reports.push(name.to_string());
            }
        }
    }
    reports
}

/// How a manifest names the runtime crate.
#[derive(Debug, Default, PartialEq)]
struct Declaration {
    declares: bool,
    renames: bool,
}

/// The parts of `text` between the `separator` signs that stand outside quotes,
/// braces and brackets.
fn split_outside(text: &str, separator: char) -> Vec<&str> {
    let (mut parts, mut start, mut depth) = (Vec::new(), 0, 0_i32);
    let (mut quote, mut escaped) = (None, false);
    for (i, c) in text.char_indices() {
        if let Some(open) = quote {
            if c == open && !escaped {
                quote = None;
            }
            escaped = open == '"' && c == '\\' && !escaped;
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            c if c == separator && depth == 0 => {
                parts.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

fn unquoted(text: &str) -> &str {
    text.trim().trim_matches(['"', '\''])
}

fn key_path(key: &str) -> Vec<&str> {
    split_outside(key, '.').into_iter().map(unquoted).collect()
}

impl Declaration {
    /// Count one key path of a manifest and the value it holds.
    fn note(&mut self, path: &[&str], value: &str) {
        let is_runtime = |name: &str| RUNTIME_CRATES.contains(&name);
        let is_table = |name: &str| name.ends_with("dependencies");
        self.declares |= path
            .windows(2)
            .any(|pair| is_table(pair[0]) && is_runtime(pair[1]));
        self.renames |= path.last() == Some(&"package")
            && path.iter().any(|name| is_table(name))
            && is_runtime(unquoted(value));
    }

    /// Read `key = value` below `prefix`, and the entries of an inline table.
    fn entry<'a>(&mut self, prefix: &[&'a str], text: &'a str) {
        let Some(key) = split_outside(text, '=').first().copied() else {
            return;
        };
        let Some(value) = text[key.len()..].strip_prefix('=').map(str::trim) else {
            return;
        };
        let mut path = prefix.to_vec();
        path.extend(key_path(key));
        self.note(&path, value);
        if let Some(inner) = value.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
            for entry in split_outside(inner, ',') {
                self.entry(&path, entry.trim());
            }
        }
    }
}

/// Reads the manifest line by line: a key path that names the runtime crate in a
/// dependency table declares it, and a `package` key there renames it.
fn declaration(manifest: &str) -> Declaration {
    let mut found = Declaration::default();
    let mut table = Vec::new();
    for line in manifest.lines() {
        let line = split_outside(line, '#')[0].trim();
        if line.starts_with('[') {
            table = key_path(line.trim_matches(['[', ']']));
            found.note(&table, "");
        } else {
            found.entry(&table, line);
        }
    }
    found
}

#[test]
fn setting_check_rejects_missing_true_overridden_commented_and_moved_setting() {
    let wrapped = |body: &str| format!("fn shared_environment() {{ {body} }}");
    let accepted = [
        wrapped("ort::init().with_telemetry(false).build()"),
        wrapped("cell.get_or_init(|| ort::init()\n    .with_telemetry(false)\n    .build())"),
        wrapped("let brace = \"}\"; ort::init().with_telemetry(false).build()"),
    ];
    for source in &accepted {
        assert_eq!(check_setting(source), Ok(()), "{source}");
    }
    let rejected = [
        wrapped("ort::init().build()"),
        wrapped("ort::init().with_telemetry(true).build()"),
        wrapped("ort::init().with_telemetry(false).with_telemetry(true).build()"),
        wrapped("ort::init() // .with_telemetry(false)\n.build()"),
        wrapped("ort::init() /* .with_telemetry(false) */ .build()"),
        wrapped("/* outer /* inner */ ort::init().with_telemetry(false).build() */ other()"),
        wrapped("let text = \"ort::init().with_telemetry(false).build()\"; other()"),
        wrapped("let spare = ort::init().with_telemetry(false).build(); ort::init().build()"),
        format!(
            "{} fn other() {{ ort::init().with_telemetry(false).build() }}",
            wrapped("ort::init().build()")
        ),
        String::from("fn other() { ort::init().with_telemetry(false).build() }"),
        wrapped("let _ = report::init().with_telemetry(false).build(); default_environment()"),
        wrapped("support::ort::init().with_telemetry(false).build()"),
    ];
    for source in &rejected {
        let message = check_setting(source).err().unwrap_or_default();
        assert!(message.contains(REQUIRED_CALL), "accepted: {source}");
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> io::Result<String> {
    std::fs::read_to_string(workspace_root().join(relative))
}

/// The member folders that the root manifest lists.
fn member_folders() -> io::Result<Vec<String>> {
    let manifest = read("Cargo.toml")?;
    let list = manifest
        .split_once("members = [")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(list, _)| list)
        .unwrap_or_default();
    Ok(list
        .split(',')
        .map(|entry| entry.trim().trim_matches('"').to_string())
        .filter(|entry| !entry.is_empty())
        .collect())
}

/// The name of each entry of a folder, and whether the entry is a folder.
type Listing<'a> = dyn Fn(&str) -> io::Result<Vec<(String, bool)>> + 'a;

/// The listing of `folder`, a path from the workspace root.
fn on_disk(folder: &str) -> io::Result<Vec<(String, bool)>> {
    std::fs::read_dir(workspace_root().join(folder))?
        .map(|entry| {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            Ok((name, entry.file_type()?.is_dir()))
        })
        .collect()
}

/// The Rust files of the member at `folder`. Build output and installed packages
/// at the top of a member are not product code, and neither are hidden folders.
fn rust_files(list: &Listing, folder: &str, files: &mut Vec<String>) -> io::Result<()> {
    walk(list, folder, true, files)
}

fn walk(list: &Listing, folder: &str, top: bool, files: &mut Vec<String>) -> io::Result<()> {
    for (name, is_folder) in list(folder)? {
        let path = format!("{folder}/{name}");
        if is_folder {
            let output = top && (name == "target" || name == "node_modules");
            if !output && !name.starts_with('.') {
                walk(list, &path, false, files)?;
            }
        } else if name.ends_with(".rs") {
            files.push(path);
        }
    }
    Ok(())
}

#[test]
fn shared_environment_builds_with_telemetry_off() -> io::Result<()> {
    let source = read(HOME)?;
    assert_eq!(check_setting(&source), Ok(()), "{HOME}");
    Ok(())
}

#[test]
fn builder_check_reports_each_listed_way_to_build_the_environment() {
    let samples = [
        "fn f() { ort::init().build(); }",
        "fn f() { ::ort::init().build(); }",
        "fn f() { ort :: init().build(); }",
        "fn f() { ort::init_from(path); }",
        "fn f() { ort::environment::init().build(); }",
        "fn f() { environment::init_from(path); }",
        "fn f(builder: EnvironmentBuilder) {}",
        "fn f() { ort::test_util::test_env(); }",
        "extern crate ort as runtime;",
        "use ort::init;",
        "use ort::init as start;",
        "use ort::{session::Session, init};",
        "use ort::environment::{self, init_from};",
        "use ::ort::{environment::{init as start}};",
        "use ort::test_util;",
        "use ort::*;",
        "use ort::environment::*;",
        "use ort as runtime;",
        "use ort::{self as runtime};",
        "use ort::environment as setup;",
        "use ort::environment::{self as setup};",
        "use ort::{environment::{self as setup}};",
        "use {ort::init, std::fs};",
        "use ort::{session::Session, test_util};",
        "use ort::{session::{Session}, self as runtime};",
        "use ort::{{self as runtime}};",
        "fn f() { ort::r#init().build(); }",
        "use ort_sys as raw;",
        "extern crate ort_sys;",
        "const A: &str = r#\"x\"#; fn f() { ort::init(); }",
        "const B: &[u8] = b\"//\"; fn f() { ort::init(); }",
        "const C: char = '\"'; fn f() { ort::init(); }",
        "fn g<'a, 'b>(x: &'a str, y: &'b str) { ort::init(); }",
        "fn f() -> impl Sized + use<> { ort::init().build() }",
        "fn f<'a>(x: &'a u8) -> impl Sized + use<'a> { ort::init(); x }",
    ];
    for source in samples {
        assert!(!builder_reports(source).is_empty(), "missed: {source}");
    }
}

#[test]
fn builder_check_reports_a_re_export_of_the_runtime_crate() {
    let samples = [
        "pub use ::ort;",
        "pub(crate) use ::ort;",
        "pub(super) use ort;",
        "pub(self) use ort;",
        "pub(in crate::wiring) use ort_sys;",
        "pub use ort::session::Session;",
        "pub use {ort::value::Tensor, std::fs};",
        "pub use std::fs; pub(crate) use ::ort;",
        "#[allow(unused)] pub use ort;",
    ];
    for source in samples {
        let reports = builder_reports(source);
        assert!(
            reports.iter().any(|report| report.contains("re-export")),
            "missed: {source}"
        );
    }
}

#[test]
fn builder_check_reports_the_runtime_crate_named_in_a_module() {
    let samples = [
        "use ::ort;",
        "use ort;",
        "use ort_sys;",
        "use ort::{self};",
        "use {ort, std::fs};",
    ];
    for source in samples {
        let reports = builder_reports(source);
        assert!(
            reports.iter().any(|report| report.contains("by name")),
            "missed: {source}"
        );
    }
}

#[test]
fn builder_check_ignores_comments_strings_and_other_names() {
    let samples = [
        "// ort::init().build()",
        "/* use ort::init; /* nested */ EnvironmentBuilder */",
        "const A: &str = \"ort::init() and EnvironmentBuilder\";",
        "const B: &str = \"quote \\\" then ort::init()\";",
        "const C: &str = r#\"a \" then ort::init()\"#;",
        "const D: &[u8] = br\"ort::init()\";",
        "fn f<'a>(x: &'a str) -> [char; 2] { ['\"', '\\''] }",
        "fn f() { cell.get_or_init(|| report::init()); }",
        "fn f() { support::ort::initial(); }",
        "use ort::environment::Environment;",
        "use ort::session::{self as session_module, Session as Loaded};",
        "use ort::value::{DynValue, Tensor};",
        "use report::init;",
        "use std::collections::*;",
        "use support::{ort, init};",
        // A path is not resolved (D1). The `use` that gives `crate::ort` its
        // meaning is reported by the two re-export and by-name tests above.
        "use crate::{wiring, ort::init};",
        "use {ort::value::Tensor, report::init};",
        "use {ort::value::Tensor, std::collections::*};",
        "pub use support::ort;",
        "pub(crate) use crate::wiring::ort;",
        "pub use report::init;",
        "use ort::value::Tensor;",
        "pub(crate) fn f() {} use ort::value::Tensor;",
        "pub struct S(u8); use ort::value::Tensor;",
        "use ort::{session::Session};",
    ];
    for source in samples {
        assert_eq!(builder_reports(source), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn manifest_check_reports_each_listed_declaration_form() {
    let plain = [
        "[dependencies]\nort = \"=2.0.0-rc.15\"",
        "[dependencies]\n\"ort\" = { version = \"2\" }",
        "[dependencies]\nort-sys = \"2\"",
        "[dev-dependencies]\nort.workspace = true",
        "[build-dependencies]\n  ort = \"2\" # comment",
        "[dependencies.ort]\nversion = \"2\"",
        "[workspace.dependencies]\nort = \"2\"",
        "[workspace.dependencies.ort-sys]\nversion = \"2\"",
        "[target.'cfg(unix)'.dependencies]\nort = \"2\"",
        "[target.'cfg(unix)'.dependencies.ort]\nversion = \"2\"",
        "dependencies.ort = \"2\"",
        "dependencies = { ort = \"2\" }",
        "[workspace]\ndependencies.ort = \"2\"",
        "[ dependencies ]\nort = \"2\"",
        "[dependencies . ort]\nversion = \"2\"",
    ];
    for manifest in plain {
        let expected = Declaration {
            declares: true,
            renames: false,
        };
        assert_eq!(declaration(manifest), expected, "{manifest}");
    }
    let renamed = [
        "[dependencies]\nruntime = { package = \"ort\", version = \"2\" }",
        "[dependencies]\nraw = { version = \"2\", package=\"ort-sys\" }",
        "[dependencies.runtime]\npackage = 'ort'",
        "[dependencies]\nruntime.package = \"ort\"\nruntime.version = \"2\"",
        "[dependencies]\nruntime = { \"package\" = \"ort\", version = \"2\" }",
        "[dependencies.runtime]\n\"package\" = \"ort\"",
        "[dependencies]\nruntime = { git = \"https://example.invalid/r#main\", package = \"ort\" }",
        "[dependencies]\nruntime = { path = \"../old}name\", package = \"ort\" }",
    ];
    for manifest in renamed {
        assert!(declaration(manifest).renames, "{manifest}");
    }
    let other = [
        "[dependencies]\nreport = \"1\"\nsupport = { package = \"ortho\" }",
        "[features]\nort = []",
        "[dependencies]\n# ort = \"2\"",
        "[package]\nname = \"ort-notes\"",
        "[package.metadata.bundle]\npackage = \"ort\"",
        "[dependencies]\nreport = { version = \"1\", features = [\"ort\"] } # package = \"ort\"",
        "[dependencies]\nreport = { registry = \"ort\" }",
    ];
    for manifest in other {
        assert_eq!(declaration(manifest), Declaration::default(), "{manifest}");
    }
}

#[test]
fn only_shared_environment_builds_the_runtime_environment() -> io::Result<()> {
    let mut files = Vec::new();
    for member in member_folders()? {
        rust_files(&on_disk, &member, &mut files)?;
    }
    let mut found = Vec::new();
    for file in &files {
        for report in builder_reports(&read(file)?) {
            found.push(format!("{file}: {report}"));
        }
    }
    // The one allowed report is the builder call inside `shared_environment`.
    assert_eq!(check_setting(&read(HOME)?), Ok(()), "{HOME}");
    // Exactly one report, so a scan that read nothing fails too.
    assert_eq!(
        found,
        [format!("{HOME}: ort::init")],
        "only shared_environment may build the runtime environment"
    );
    Ok(())
}

#[test]
fn only_engine_host_depends_on_the_runtime_crate() -> io::Result<()> {
    let mut manifests = vec![String::from("Cargo.toml")];
    for member in member_folders()? {
        manifests.push(format!("{member}/Cargo.toml"));
    }
    let (mut declaring, mut renaming) = (Vec::new(), Vec::new());
    for manifest in manifests {
        let found = declaration(&read(&manifest)?);
        if found.renames {
            renaming.push(manifest.clone());
        }
        if found.declares || found.renames {
            declaring.push(manifest);
        }
    }
    assert_eq!(
        renaming,
        Vec::<String>::new(),
        "the runtime crate must keep its own name"
    );
    assert_eq!(
        declaring,
        [OWNER_MANIFEST],
        "only {OWNER_MANIFEST} may declare the runtime crate"
    );
    Ok(())
}

#[test]
fn scan_skips_hidden_folders_and_top_level_build_output() -> io::Result<()> {
    // A tree in memory; a name that ends with `/` is a folder.
    let tree = |folder: &str| {
        let names: &[&str] = match folder {
            "member" => &["target/", "node_modules/", ".hidden/", "src/"],
            "member/src" => &["target/", "node_modules/", ".hidden/", "lib.rs", "notes.md"],
            _ => &["file.rs"],
        };
        Ok(names
            .iter()
            .map(|name| (name.trim_end_matches('/').into(), name.ends_with('/')))
            .collect())
    };
    let mut files = Vec::new();
    rust_files(&tree, "member", &mut files)?;
    files.sort();
    assert_eq!(
        files,
        [
            "member/src/lib.rs",
            "member/src/node_modules/file.rs",
            "member/src/target/file.rs"
        ]
    );
    Ok(())
}
