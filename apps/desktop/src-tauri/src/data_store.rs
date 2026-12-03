//! The database of the app: where it is, and the open at start (D-134).
//! A database that does not open stays as it is, and the app starts without
//! it. One fixed line with a code says why.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use store::{Store, StoreError};

const NO_HOME: &str = "E_STORE_NO_HOME";

/// The result of the start step: the open store, or no store and one code.
pub struct DataStore {
    pub store: Option<Arc<Mutex<Store>>>,
    pub code: Option<&'static str>,
}

/// The database file: `<home>/Library/Application Support/Interlo/interlo.db`.
/// A missing or relative `HOME` gives none: a relative path would put the
/// database in whatever folder the app started in.
pub fn database_path(home: Option<OsString>) -> Option<PathBuf> {
    let home = PathBuf::from(home?);
    home.is_absolute()
        .then(|| home.join("Library/Application Support/Interlo/interlo.db"))
}

/// Open the database under the home folder `home`. A failure writes one line
/// with its code to `log`, with no path and no text from the file.
pub fn start(home: Option<OsString>, log: &mut dyn Write) -> DataStore {
    let opened = database_path(home)
        .ok_or(NO_HOME)
        .and_then(|path| Store::open(path).map_err(|error| code_of(&error)));
    match opened {
        Ok(store) => DataStore {
            store: Some(Arc::new(Mutex::new(store))),
            code: None,
        },
        Err(code) => {
            // A log that cannot be written must not stop the app.
            let _ = writeln!(log, "{code} no database is open");
            DataStore {
                store: None,
                code: Some(code),
            }
        }
    }
}

fn code_of(error: &StoreError) -> &'static str {
    match error {
        StoreError::IncompatibleSchema { .. } => "E_STORE_INCOMPATIBLE",
        StoreError::UnknownSchema { .. } => "E_STORE_UNKNOWN_SCHEMA",
        _ => "E_STORE_OPEN",
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::session::testing::Folder;

    /// A start with this `HOME`, and what it wrote to the log.
    fn started(home: Option<OsString>) -> (DataStore, String) {
        let mut log = Vec::new();
        let result = start(home, &mut log);
        (result, String::from_utf8(log).unwrap())
    }

    fn database_under(home: &Folder) -> PathBuf {
        database_path(Some(home.path().into())).unwrap()
    }

    /// A database of this build that the statements in `change` then alter.
    fn changed_database(path: &Path, change: &str) {
        let store = Store::open(path).unwrap();
        store.conn().execute_batch(change).unwrap();
        // Closed in rollback journal mode: the file has no log, and a refused
        // open must not make one.
        store
            .conn()
            .execute_batch("PRAGMA journal_mode = DELETE;")
            .unwrap();
    }

    /// The bytes of the database file and of its write-ahead log; none for a
    /// folder or a missing file.
    fn bytes_of(path: &Path) -> [Option<Vec<u8>>; 2] {
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        [fs::read(path).ok(), fs::read(PathBuf::from(wal)).ok()]
    }

    /// The names of everything in the folder of `path`.
    fn entries_beside(path: &Path) -> Vec<String> {
        fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn the_path_is_in_the_app_data_folder() {
        assert_eq!(
            database_path(Some("/Users/someone".into())),
            Some(PathBuf::from(
                "/Users/someone/Library/Application Support/Interlo/interlo.db"
            ))
        );
    }

    #[test]
    fn the_path_needs_an_absolute_home() {
        let relative = format!("interlo-relative-home-{}", std::process::id());
        // What a relative or an empty value would create in the working folder.
        let created = [Path::new(&relative), Path::new("Library")];
        for path in created {
            assert!(!path.exists(), "{path:?} is there before the test");
        }

        let mut results = Vec::new();
        for home in [None, Some("".into()), Some(relative.clone().into())] {
            let (result, log) = started(home.clone());
            results.push((home, result.store.is_some(), result.code, log));
        }
        let left: Vec<_> = created.into_iter().filter(|path| path.exists()).collect();
        for path in &left {
            fs::remove_dir_all(path).unwrap();
        }

        assert!(left.is_empty(), "created: {left:?}");
        for (home, opened, code, log) in results {
            assert!(!opened, "{home:?}");
            assert_eq!(code, Some("E_STORE_NO_HOME"), "{home:?}");
            assert_eq!(log, "E_STORE_NO_HOME no database is open\n", "{home:?}");
        }
    }

    #[test]
    fn the_start_step_creates_the_file_and_keeps_rows() {
        let home = Folder::new();
        {
            let (first, log) = started(Some(home.path().into()));
            assert_eq!((first.code, log.as_str()), (None, ""));
            assert!(database_under(&home).is_file());
            let store = Arc::into_inner(first.store.unwrap())
                .unwrap()
                .into_inner()
                .unwrap();
            assert_eq!(store.schema_version().unwrap(), store::SCHEMA_VERSION);
            store.insert_meeting("m1", "kept", 7).unwrap();
        }

        let (second, log) = started(Some(home.path().into()));

        assert_eq!((second.code, log.as_str()), (None, ""));
        let store = Arc::into_inner(second.store.unwrap())
            .unwrap()
            .into_inner()
            .unwrap();
        let title: String = store
            .conn()
            .query_row("SELECT title FROM meetings WHERE id = 'm1'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(title, "kept");
    }

    #[test]
    fn a_database_that_does_not_open_is_kept_and_reported_by_code() {
        type Fixture = fn(&Path);
        let cases: [(&str, Fixture, &str); 4] = [
            (
                "a newer incompatible database",
                |path| {
                    changed_database(
                        path,
                        "INSERT INTO schema_migrations (version, name, applied_ms, incompatible)
                         VALUES (3, 'later', 0, 1);
                         PRAGMA user_version = 3;",
                    );
                },
                "E_STORE_INCOMPATIBLE",
            ),
            (
                "a database without its migration record",
                |path| changed_database(path, "DELETE FROM schema_migrations;"),
                "E_STORE_UNKNOWN_SCHEMA",
            ),
            (
                "a file that is not a database",
                |path| {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, [b'x'; 4096]).unwrap();
                },
                "E_STORE_OPEN",
            ),
            (
                "a folder at the database path",
                |path| fs::create_dir_all(path).unwrap(),
                "E_STORE_OPEN",
            ),
        ];

        for (case, make, expected) in cases {
            let home = Folder::new();
            let path = database_under(&home);
            make(&path);
            let before = bytes_of(&path);
            let was_folder = path.is_dir();

            let (result, log) = started(Some(home.path().into()));

            assert!(result.store.is_none(), "{case}");
            assert_eq!(result.code, Some(expected), "{case}");
            assert_eq!(log, format!("{expected} no database is open\n"), "{case}");
            assert!(bytes_of(&path) == before, "{case}: the files changed");
            assert_eq!(path.is_dir(), was_folder, "{case}");
            assert_eq!(entries_beside(&path), ["interlo.db"], "{case}");
        }
    }
}
