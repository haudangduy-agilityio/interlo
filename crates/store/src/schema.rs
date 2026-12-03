//! The schema version of the database file: the migrations that this build
//! holds, their records, and the rule that decides whether a file may be opened.

use crate::{ms_to_sql, StoreError};
use rusqlite::types::Value;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};

/// One numbered change of the schema.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Migration {
    pub version: i64,
    pub name: &'static str,
    /// True when a build that does not hold this migration must not open the
    /// database (D-125).
    pub incompatible: bool,
    pub sql: &'static str,
}

/// The migrations of this build, in version order.
pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "schema_v1",
        incompatible: false,
        sql: include_str!("../migrations/0001_schema_v1.sql"),
    },
    Migration {
        version: 2,
        name: "corrections",
        incompatible: false,
        sql: include_str!("../migrations/0002_corrections.sql"),
    },
];

/// Schema version that this build writes, stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = MIGRATIONS[MIGRATIONS.len() - 1].version;

/// What the version rule says about a database that may be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    /// The migrations above this version are pending. 0 for a new database.
    Behind(i64),
    /// Nothing to apply: the supported version, or a newer additive one.
    Ready,
}

/// Read the schema version and the migration records and apply the version
/// rule. Writes nothing. The caller holds a transaction, so that every read
/// sees one state of the file.
pub(crate) fn inspect(conn: &Connection, migrations: &[Migration]) -> Result<Found, StoreError> {
    let supported = migrations.last().map_or(0, |m| m.version);
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let unknown = || StoreError::UnknownSchema { found: version };
    if version == 0 {
        let used: bool =
            conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master)", [], |r| {
                r.get(0)
            })?;
        return if used {
            Err(unknown())
        } else {
            Ok(Found::Behind(0))
        };
    }
    if version < 0 {
        return Err(unknown());
    }
    let records = read_records(conn)?.ok_or_else(unknown)?;
    let complete = i64::try_from(records.len()).ok() == Some(version)
        && records
            .iter()
            .zip(1_i64..)
            .all(|((recorded, _), expected)| *recorded == Value::Integer(expected));
    if !complete {
        return Err(unknown());
    }
    // A mark on a version that this build holds has no effect.
    let unusable = records
        .iter()
        .zip(1_i64..)
        .any(|((_, incompatible), v)| v > supported && *incompatible != Value::Integer(0));
    if unusable {
        return Err(StoreError::IncompatibleSchema {
            found: version,
            supported,
        });
    }
    Ok(if version < supported {
        Found::Behind(version)
    } else {
        Found::Ready
    })
}

/// The (version, incompatible) values of the records in version order, or
/// `None` when the file has no record table.
fn read_records(conn: &Connection) -> rusqlite::Result<Option<Vec<(Value, Value)>>> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
         WHERE type = 'table' AND name = 'schema_migrations')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    let mut stmt =
        conn.prepare("SELECT version, incompatible FROM schema_migrations ORDER BY version")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map(Some)
}

/// Apply every pending migration in one transaction: all of them, or none.
pub(crate) fn apply_pending(
    conn: &Connection,
    migrations: &[Migration],
    now_ms: u64,
) -> Result<(), StoreError> {
    // The write lock is taken first and the file is inspected again under it:
    // another open may have migrated it since the first inspection.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if let Found::Behind(version) = inspect(&tx, migrations)? {
        let applied_ms = ms_to_sql(now_ms)?;
        for migration in migrations.iter().filter(|m| m.version > version) {
            tx.execute_batch(migration.sql)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, name, applied_ms, incompatible)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    migration.version,
                    migration.name,
                    applied_ms,
                    migration.incompatible
                ],
            )?;
            tx.pragma_update(None, "user_version", migration.version)?;
        }
    }
    Ok(tx.commit()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{
        bytes, count, event, leaves_its_log, mode_of, plain, records, schema_of, user_version,
        wal_of, TempDir,
    };
    use crate::{rebuild_all, Store, StoreError};
    use std::path::Path;

    const NOW_MS: u64 = 1_800_000_000_000;

    const TABLES: [&str; 15] = [
        "meetings",
        "utterances",
        "speakers",
        "summaries",
        "insights",
        "notes",
        "tags",
        "tasks",
        "jobs",
        "models",
        "settings",
        "events",
        "schema_migrations",
        "notes_fts",
        "utterance_corrections",
    ];

    fn assert_new_schema(s: &Store, case: &str) {
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION, "{case}");
        let found = records(s.conn());
        assert_eq!(found.len(), 2, "{case}: {found:?}");
        for (record, expected) in found.iter().zip([(1, "schema_v1"), (2, "corrections")]) {
            let (version, name, applied_ms, incompatible) = record;
            assert_eq!((*version, name.as_str()), expected, "{case}");
            assert!(*applied_ms > 0, "{case}: {applied_ms}");
            assert_eq!(*incompatible, 0, "{case}");
        }
        for table in TABLES {
            let found: i64 = s
                .conn()
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE name = ?1 AND type = 'table'",
                    params![table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, 1, "{case}: missing table {table}");
        }
        let secure_delete: i64 = s
            .conn()
            .query_row(
                "SELECT v FROM notes_fts_config WHERE k = 'secure-delete'",
                [],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("{case}: search index secure delete: {e}"));
        assert_eq!(secure_delete, 1, "{case}: search index secure delete");
    }

    /// The migration list of a build that holds only migration 1.
    fn v1() -> &'static [Migration] {
        &MIGRATIONS[..1]
    }

    /// Open as a build that holds only migration 1 does.
    fn open_v1(db: &Path) -> Result<Store, StoreError> {
        Store::open_with(db, v1(), NOW_MS, rebuild_all)
    }

    /// A version-1 database with one meeting row, closed cleanly.
    fn closed_v1(db: &Path) {
        let s = open_v1(db).unwrap();
        s.insert_meeting("m_old", "kept", 1).unwrap();
    }

    /// Writes the meeting row `m1` so that it stays in the log of the database.
    fn leave_row_in_log(db: &Path) {
        leaves_its_log(db)
            .execute(
                "INSERT INTO meetings VALUES ('m1', 'in the log', 1, NULL)",
                [],
            )
            .unwrap();
    }

    /// Turns a version-1 database into a newer one: one more table, one more
    /// nullable column, and the given `(version, incompatible)` records.
    fn make_newer(conn: &Connection, version: i64, newer: &[(i64, i64)]) {
        conn.execute_batch(
            "CREATE TABLE extra (id TEXT PRIMARY KEY);
             ALTER TABLE meetings ADD COLUMN place TEXT;",
        )
        .unwrap();
        for (record, incompatible) in newer {
            conn.execute(
                "INSERT INTO schema_migrations VALUES (?1, 'later', ?2, ?3)",
                params![record, ms_to_sql(NOW_MS).unwrap(), incompatible],
            )
            .unwrap();
        }
        conn.pragma_update(None, "user_version", version).unwrap();
    }

    /// A newer, incompatible database whose changes are still in its log, with
    /// no connection open.
    fn incompatible_with_frames_in_its_log(db: &Path) {
        closed_v1(db);
        let conn = leaves_its_log(db);
        make_newer(&conn, 2, &[(2, 1)]);
        drop(conn);
        assert!(!bytes(&wal_of(db)).unwrap().is_empty(), "precondition");
    }

    fn assert_incompatible(result: Result<Store, StoreError>, found: i64) {
        match result {
            Err(StoreError::IncompatibleSchema {
                found: f,
                supported: 1,
            }) => assert_eq!(f, found),
            other => panic!("expected incompatible schema, got {:?}", other.err()),
        }
    }

    #[test]
    fn a_new_or_empty_file_opens_at_version_2_with_one_record_per_migration() {
        for (empty_file, empty_log) in [(false, false), (true, false), (false, true), (true, true)]
        {
            let case = format!("empty file {empty_file}, empty log {empty_log}");
            let dir = TempDir::new();
            let db = dir.db();
            if empty_file {
                std::fs::write(&db, b"").unwrap();
            }
            if empty_log {
                std::fs::write(wal_of(&db), b"").unwrap();
            }
            let s = Store::open(&db).unwrap_or_else(|e| panic!("{case}: {e}"));
            assert_new_schema(&s, &case);
        }
    }

    #[test]
    fn a_database_with_no_table_at_version_0_is_new() {
        let dir = TempDir::new();
        let db = dir.db();
        {
            let conn = plain(&db);
            conn.execute_batch("CREATE TABLE scratch (x); DROP TABLE scratch;")
                .unwrap();
            assert_eq!(user_version(&conn), 0, "precondition");
            assert!(schema_of(&conn).is_empty(), "precondition");
        }
        assert!(bytes(&db).unwrap().len() > 1, "precondition: a header");

        let s = Store::open(&db).unwrap();

        assert_new_schema(&s, "header only");
    }

    #[test]
    fn a_newer_additive_database_opens_and_stays_as_it_is() {
        let dir = TempDir::new();
        let db = dir.db();
        closed_v1(&db);
        let before = {
            let conn = plain(&db);
            make_newer(&conn, 2, &[(2, 0)]);
            schema_of(&conn)
        };

        let s = open_v1(&db).unwrap();

        let old: String = s
            .conn()
            .query_row("SELECT title FROM meetings WHERE id = 'm_old'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(old, "kept");
        s.insert_meeting("m_new", "written", 2).unwrap();
        s.conn()
            .execute_batch(
                "INSERT INTO utterances (id, meeting_id, source_id, start_ms, end_ms, status,
                     language, revision, text)
                 VALUES ('u1', 'm_new', 'incoming', 0, 1, 'final', 'en', 1, 'line');",
            )
            .unwrap();
        let written = event("e1", "m_new", 1, "line");
        s.journal().append(&written).unwrap();
        assert_eq!(count(s.conn(), "meetings"), 2);
        assert_eq!(count(s.conn(), "utterances"), 1);
        let read_back: (String, String) = s
            .conn()
            .query_row(
                "SELECT m.title, u.text FROM meetings m JOIN utterances u ON u.meeting_id = m.id
                 WHERE m.id = 'm_new'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(read_back, ("written".to_string(), "line".to_string()));
        assert_eq!(s.journal().load("m_new").unwrap(), [written]);
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(schema_of(s.conn()), before);
    }

    #[test]
    fn an_incompatible_database_is_refused_and_unchanged() {
        let dir = TempDir::new();
        let db = dir.db();
        closed_v1(&db);
        {
            let conn = plain(&db);
            // Rollback journal mode: a switch to WAL would change the file.
            conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
            make_newer(&conn, 2, &[(2, 1)]);
        }
        let before = bytes(&db).unwrap();

        assert_incompatible(open_v1(&db), 2);

        assert!(bytes(&db).unwrap() == before, "the database file changed");
        assert!(bytes(&wal_of(&db)).is_none(), "a log appeared");
    }

    #[test]
    fn a_database_two_versions_ahead_and_incompatible_is_refused_by_this_build() {
        let dir = TempDir::new();
        let db = dir.db();
        drop(Store::open(&db).unwrap());
        {
            let conn = plain(&db);
            conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
            conn.execute(
                "INSERT INTO schema_migrations VALUES (3, 'later', 1, 1)",
                [],
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 3).unwrap();
        }
        let before = bytes(&db).unwrap();

        assert!(matches!(
            Store::open(&db),
            Err(StoreError::IncompatibleSchema {
                found: 3,
                supported: 2
            })
        ));

        assert!(bytes(&db).unwrap() == before, "the database file changed");
    }

    #[test]
    fn a_refused_database_with_frames_in_its_log_keeps_its_bytes() {
        let dir = TempDir::new();
        let db = dir.db();
        incompatible_with_frames_in_its_log(&db);
        let main_before = bytes(&db).unwrap();
        let log_before = bytes(&wal_of(&db)).unwrap();

        assert_incompatible(open_v1(&db), 2);

        assert!(
            bytes(&db).unwrap() == main_before,
            "the database file changed"
        );
        assert!(
            bytes(&wal_of(&db)) == Some(log_before),
            "the write-ahead log changed"
        );
    }

    #[test]
    fn every_newer_record_is_checked() {
        let dir = TempDir::new();
        let db = dir.db();
        closed_v1(&db);
        make_newer(&plain(&db), 3, &[(2, 1), (3, 0)]);
        let before = bytes(&db).unwrap();

        assert_incompatible(open_v1(&db), 3);
        assert!(bytes(&db).unwrap() == before, "the database file changed");

        let dir = TempDir::new();
        let db = dir.db();
        closed_v1(&db);
        make_newer(&plain(&db), 3, &[(2, 0), (3, 0)]);
        let s = open_v1(&db).unwrap();
        assert_eq!(s.schema_version().unwrap(), 3);
    }

    #[test]
    fn a_mark_on_a_known_version_does_not_stop_the_open() {
        let dir = TempDir::new();
        let db = dir.db();
        closed_v1(&db);
        let changed = plain(&db)
            .execute("UPDATE schema_migrations SET incompatible = 1", [])
            .unwrap();
        assert_eq!(changed, 1, "precondition");

        let s = open_v1(&db).unwrap();

        assert_eq!(s.schema_version().unwrap(), 1);
    }

    #[test]
    fn a_flag_other_than_zero_is_incompatible() {
        let dir = TempDir::new();
        let db = dir.db();
        closed_v1(&db);
        plain(&db)
            .execute_batch(
                "DROP TABLE schema_migrations;
                 CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT,
                     applied_ms INTEGER, incompatible INTEGER);
                 INSERT INTO schema_migrations VALUES (1, 'schema_v1', 1, 0), (2, 'later', 2, 2);
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        let before = bytes(&db).unwrap();

        assert_incompatible(open_v1(&db), 2);

        assert!(bytes(&db).unwrap() == before, "the database file changed");
    }

    #[test]
    fn missing_or_extra_records_are_an_unknown_schema() {
        let cases: [(&str, bool, &str, i64); 6] = [
            (
                "no record for the version",
                true,
                "PRAGMA user_version = 2",
                2,
            ),
            (
                "a gap in the records",
                true,
                "INSERT INTO schema_migrations VALUES (3, 'later', 1, 0);
                 PRAGMA user_version = 3",
                3,
            ),
            (
                "a record above the version",
                true,
                "INSERT INTO schema_migrations VALUES (2, 'later', 1, 0)",
                1,
            ),
            (
                "tables but no record table",
                true,
                "DROP TABLE schema_migrations",
                1,
            ),
            (
                "version 0 with a table",
                false,
                "CREATE TABLE events (event_id TEXT PRIMARY KEY)",
                0,
            ),
            ("a negative version", true, "PRAGMA user_version = -1", -1),
        ];
        for (case, from_v1, change, expected) in cases {
            let dir = TempDir::new();
            let db = dir.db();
            if from_v1 {
                closed_v1(&db);
            }
            plain(&db).execute_batch(change).unwrap();
            let before = bytes(&db).unwrap();

            let result = open_v1(&db);

            assert!(
                matches!(result, Err(StoreError::UnknownSchema { found }) if found == expected),
                "{case}: {:?}",
                result.err()
            );
            assert!(bytes(&db).unwrap() == before, "{case}: the file changed");
        }
    }

    #[test]
    fn a_file_that_is_not_a_database_is_refused_and_kept() {
        let dir = TempDir::new();
        let db = dir.db();
        let content = vec![b'x'; 4096];
        std::fs::write(&db, &content).unwrap();

        assert!(Store::open(&db).is_err());

        assert!(bytes(&db) == Some(content), "the file changed");
    }

    #[test]
    fn a_failing_migration_leaves_nothing_behind() {
        let broken = [
            MIGRATIONS[0],
            Migration {
                version: 2,
                name: "broken",
                incompatible: false,
                sql: "CREATE TABLE half (x); INSERT INTO missing_table VALUES (1);",
            },
        ];

        // (a) a new database.
        let dir = TempDir::new();
        let db = dir.db();
        assert!(Store::open_with(&db, &broken, NOW_MS, rebuild_all).is_err());
        {
            let conn = plain(&db);
            assert_eq!(user_version(&conn), 0);
            assert!(schema_of(&conn).is_empty(), "{:?}", schema_of(&conn));
        }

        // (b) a version-1 database whose row is still in the log.
        let dir = TempDir::new();
        let db = dir.db();
        drop(open_v1(&db).unwrap());
        leave_row_in_log(&db);
        assert!(!bytes(&wal_of(&db)).unwrap().is_empty(), "precondition");
        let main_before = bytes(&db).unwrap();

        assert!(Store::open_with(&db, &broken, NOW_MS, rebuild_all).is_err());

        assert!(
            bytes(&db).unwrap() == main_before,
            "the database file changed"
        );
        let conn = plain(&db);
        assert_eq!(user_version(&conn), 1);
        assert!(!schema_of(&conn).iter().any(|o| o.contains("half")));
        assert_eq!(records(&conn).len(), 1);
        assert_eq!(count(&conn, "meetings"), 1);
    }

    #[test]
    fn a_pending_migration_is_applied_once() {
        let list = [
            MIGRATIONS[0],
            Migration {
                version: 2,
                name: "extra",
                incompatible: true,
                sql: "CREATE TABLE extra (id TEXT PRIMARY KEY);",
            },
        ];
        let dir = TempDir::new();
        let db = dir.db();
        closed_v1(&db);

        let first = Store::open_with(&db, &list, NOW_MS, rebuild_all).unwrap();
        assert_eq!(first.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(
            records(first.conn())[1],
            (2, "extra".to_string(), ms_to_sql(NOW_MS).unwrap(), 1)
        );
        assert_eq!(count(first.conn(), "meetings"), 1);
        let objects = schema_of(first.conn());
        drop(first);

        let second = Store::open_with(&db, &list, NOW_MS + 1, rebuild_all).unwrap();
        assert_eq!(records(second.conn()).len(), 2);
        assert_eq!(records(second.conn())[1].2, ms_to_sql(NOW_MS).unwrap());
        assert_eq!(schema_of(second.conn()), objects);
    }

    #[test]
    fn a_refused_file_and_its_log_are_still_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let db = dir.db();
        incompatible_with_frames_in_its_log(&db);
        for file in [db.clone(), wal_of(&db)] {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }

        assert_incompatible(open_v1(&db), 2);

        assert_eq!(mode_of(&db), 0o600, "database file");
        assert_eq!(mode_of(&wal_of(&db)), 0o600, "-wal file");
    }

    #[test]
    fn an_accepted_open_empties_the_log() {
        for with_reader in [false, true] {
            let dir = TempDir::new();
            let db = dir.db();
            closed_v1(&db);
            leave_row_in_log(&db);
            assert!(!bytes(&wal_of(&db)).unwrap().is_empty(), "precondition");
            let reader = with_reader.then(|| {
                let reader = plain(&db);
                reader
                    .execute_batch("BEGIN; SELECT count(*) FROM meetings;")
                    .unwrap();
                reader
            });

            let s = Store::open(&db).unwrap_or_else(|e| panic!("reader {with_reader}: {e}"));

            assert_eq!(count(s.conn(), "meetings"), 2, "reader {with_reader}");
            if reader.is_none() {
                assert_eq!(bytes(&wal_of(&db)).unwrap().len(), 0);
            }
        }
    }

    #[test]
    fn an_empty_or_missing_file_with_a_log_is_refused_and_kept() {
        use std::os::unix::fs::PermissionsExt;
        let committed_rows = {
            let dir = TempDir::new();
            let db = dir.db();
            closed_v1(&db);
            leave_row_in_log(&db);
            bytes(&wal_of(&db)).unwrap()
        };
        assert!(committed_rows.len() > 1, "precondition");
        // Name, content of the database file (None: no file), content of the log.
        type Case<'a> = (&'a str, Option<&'a [u8]>, &'a [u8]);
        let cases: [Case; 4] = [
            ("empty file", Some(b""), b"w"),
            ("1 byte file", Some(b"x"), b"w"),
            ("no file", None, b"w"),
            ("empty file, committed rows", Some(b""), &committed_rows),
        ];
        for (case, main, log) in cases {
            let dir = TempDir::new();
            let db = dir.db();
            let mut files = vec![wal_of(&db)];
            std::fs::write(wal_of(&db), log).unwrap();
            if let Some(content) = main {
                std::fs::write(&db, content).unwrap();
                files.push(db.clone());
            }
            for file in &files {
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).unwrap();
            }

            let result = Store::open(&db);

            assert!(
                matches!(result, Err(StoreError::UnknownSchema { found: 0 })),
                "{case}: {:?}",
                result.err()
            );
            assert!(bytes(&wal_of(&db)).as_deref() == Some(log), "{case}: log");
            assert!(bytes(&db).as_deref() == main, "{case}: database file");
            for file in &files {
                assert_eq!(mode_of(file), 0o600, "{case}: {}", file.display());
            }
        }
    }

    #[test]
    fn a_link_to_an_empty_file_with_a_log_is_refused_and_kept() {
        for target_exists in [false, true] {
            let case = format!("target exists {target_exists}");
            let dir = TempDir::new();
            let (link, target) = (dir.db(), dir.path().join("moved.db"));
            if target_exists {
                std::fs::write(&target, b"").unwrap();
            }
            std::fs::write(wal_of(&target), b"log data").unwrap();
            // A relative link, as a moved database often has.
            std::os::unix::fs::symlink("moved.db", &link).unwrap();

            let result = Store::open(&link);

            assert!(
                matches!(result, Err(StoreError::UnknownSchema { found: 0 })),
                "{case}: {:?}",
                result.err()
            );
            assert!(
                bytes(&wal_of(&target)).as_deref() == Some(b"log data"),
                "{case}: log"
            );
            assert_eq!(target.exists(), target_exists, "{case}: target");
        }
    }

    #[test]
    fn a_link_to_a_database_tightens_the_files_of_the_target() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let (link, target) = (dir.db(), dir.path().join("moved.db"));
        closed_v1(&target);
        leave_row_in_log(&target);
        for file in [target.clone(), wal_of(&target)] {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let s = Store::open(&link).unwrap();

        assert_eq!(count(s.conn(), "meetings"), 2);
        assert_eq!(mode_of(&target), 0o600, "database file");
        assert_eq!(mode_of(&wal_of(&target)), 0o600, "-wal file");
    }

    #[test]
    fn a_database_without_write_access_is_tightened_and_opened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let db = dir.db();
        closed_v1(&db);
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o444)).unwrap();

        let s = Store::open(&db).unwrap();

        assert_eq!(count(s.conn(), "meetings"), 1);
        assert_eq!(mode_of(&db), 0o600);
    }

    #[test]
    fn a_folder_at_the_database_path_is_refused_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        for through_link in [false, true] {
            let case = format!("through a link {through_link}");
            let dir = TempDir::new();
            let db = dir.db();
            let folder = if through_link {
                let folder = dir.path().join("documents");
                std::os::unix::fs::symlink(&folder, &db).unwrap();
                folder
            } else {
                db.clone()
            };
            std::fs::create_dir(&folder).unwrap();
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();

            assert!(Store::open(&db).is_err(), "{case}");

            assert_eq!(mode_of(&folder), 0o700, "{case}");
        }
    }

    #[test]
    fn a_link_into_a_missing_folder_is_refused_and_creates_nothing() {
        let dir = TempDir::new();
        let gone = dir.path().join("gone");
        std::os::unix::fs::symlink(gone.join("moved.db"), dir.db()).unwrap();

        assert!(Store::open(dir.db()).is_err());

        assert!(!gone.exists(), "a folder was created");
    }

    /// The tables that migration 1 creates, with their rows as plain values.
    const V1_TABLES: [&str; 13] = [
        "meetings",
        "utterances",
        "speakers",
        "summaries",
        "insights",
        "tags",
        "notes",
        "tasks",
        "jobs",
        "models",
        "settings",
        "events",
        "schema_migrations",
    ];

    fn rows_of(conn: &Connection, table: &str) -> Vec<Vec<Value>> {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY 1"))
            .unwrap();
        let width = stmt.column_count();
        let rows = stmt
            .query_map([], |r| (0..width).map(|i| r.get::<_, Value>(i)).collect())
            .unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    /// One row in every table that migration 1 creates (the journal included).
    fn fill_v1(s: &Store) {
        s.conn()
            .execute_batch(
                "INSERT INTO meetings VALUES ('m1', 'kept', 1, NULL);
                 INSERT INTO utterances (id, meeting_id, source_id, start_ms, end_ms, status,
                     language, revision, text)
                     VALUES ('u1', 'm1', 'incoming', 0, 1, 'final', 'en', 1, 'saved line');
                 INSERT INTO speakers VALUES ('m1', 'sp1', 'Ann');
                 INSERT INTO summaries VALUES ('s1', 'm1', 'body', 5);
                 INSERT INTO insights VALUES ('i1', 'm1', 'kind', 'body', '[\"u1\"]');
                 INSERT INTO tags VALUES ('work');
                 INSERT INTO notes (id, meeting_id, text, tag, created_ms)
                     VALUES ('n1', 'm1', 'note', 'work', 6);
                 INSERT INTO tasks VALUES ('t1', 'm1', 'task', 7, 'open');
                 INSERT INTO jobs (id, meeting_id, kind, state, run_at_ms)
                     VALUES ('j1', 'm1', 'summary', 'queued', 8);
                 INSERT INTO models VALUES ('mod1', 'https://example.test/m', 'ab', 3, 9);
                 INSERT INTO settings VALUES ('k', 'v');",
            )
            .unwrap();
        s.journal()
            .append(&event("e1", "m1", 1, "saved line"))
            .unwrap();
    }

    #[test]
    fn migration_2_keeps_every_old_row() {
        let dir = TempDir::new();
        let db = dir.db();
        let before: Vec<Vec<Vec<Value>>> = {
            let s = Store::open_with(&db, v1(), NOW_MS, rebuild_all).unwrap();
            fill_v1(&s);
            V1_TABLES.iter().map(|t| rows_of(s.conn(), t)).collect()
        };
        assert!(before.iter().all(|rows| !rows.is_empty()), "precondition");

        let s = Store::open(&db).unwrap();

        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
        let after: Vec<Vec<Vec<Value>>> = V1_TABLES.iter().map(|t| rows_of(s.conn(), t)).collect();
        for ((table, old), new) in V1_TABLES.iter().zip(&before).zip(&after) {
            if *table == "schema_migrations" {
                assert_eq!(&new[..1], &old[..], "{table}: the first record");
                assert_eq!(new.len(), 2, "{table}: the record of migration 2");
            } else {
                assert_eq!(new, old, "{table}");
            }
        }
    }

    #[test]
    fn migration_2_is_additive_and_compatible() {
        assert_eq!(MIGRATIONS.len(), 2);
        let second = &MIGRATIONS[1];
        assert_eq!((second.version, second.name), (2, "corrections"));
        assert!(!second.incompatible);
        for word in ["ALTER", "DROP", "RENAME"] {
            assert!(
                !second.sql.to_uppercase().contains(word),
                "migration 2 holds {word}"
            );
        }

        let dir = TempDir::new();
        let old_db = dir.path().join("old.db");
        let new_db = dir.path().join("new.db");
        let old = Store::open_with(&old_db, v1(), NOW_MS, rebuild_all).unwrap();
        let new = Store::open(&new_db).unwrap();
        // No table of migration 1 gained, lost or changed a column, and every
        // object of migration 1 is unchanged.
        for table in V1_TABLES {
            let columns = |s: &Store| -> Vec<Vec<Value>> {
                let mut stmt = s
                    .conn()
                    .prepare(&format!("PRAGMA table_info({table})"))
                    .unwrap();
                let rows = stmt
                    .query_map([], |r| (0..6).map(|i| r.get::<_, Value>(i)).collect())
                    .unwrap();
                rows.collect::<Result<_, _>>().unwrap()
            };
            assert_eq!(columns(&new), columns(&old), "{table}");
        }
        let (old_objects, new_objects) = (schema_of(old.conn()), schema_of(new.conn()));
        assert!(old_objects.iter().all(|o| new_objects.contains(o)));
        let added: Vec<_> = new_objects
            .iter()
            .filter(|o| !old_objects.contains(o))
            .collect();
        assert!(
            added
                .iter()
                .all(|o| o.contains("utterance_corrections") || o.contains("sqlite_sequence")),
            "{added:?}"
        );
        assert!(!added.is_empty());
    }

    #[test]
    fn version_1_build_opens_a_version_2_file() {
        let dir = TempDir::new();
        let db = dir.db();
        {
            let s = Store::open(&db).unwrap();
            fill_v1(&s);
            s.conn()
                .execute(
                    "INSERT INTO utterance_corrections (meeting_id, utterance_id, text, created_ms)
                     VALUES ('m1', 'u1', 'fixed line', 10)",
                    [],
                )
                .unwrap();
            assert_eq!(s.schema_version().unwrap(), 2, "precondition");
        }

        let s = Store::open_with(&db, v1(), NOW_MS, rebuild_all).unwrap();

        assert_eq!(s.schema_version().unwrap(), 2);
        assert_eq!(records(s.conn()).len(), 2);
        assert_eq!(count(s.conn(), "utterance_corrections"), 1);
        s.insert_meeting("m_new", "written by the older build", 2)
            .unwrap();
        assert_eq!(count(s.conn(), "meetings"), 2);
    }

    #[test]
    fn opens_at_the_same_moment_all_succeed() {
        const OPENS: usize = 4;
        for round in 0..100 {
            let dir = TempDir::new();
            let db = dir.db();
            let start = std::sync::Barrier::new(OPENS);
            std::thread::scope(|scope| {
                let opens: Vec<_> = (0..OPENS)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            Store::open(&db)
                        })
                    })
                    .collect();
                for open in opens {
                    let result = open.join().unwrap();
                    assert!(result.is_ok(), "round {round}: {:?}", result.err());
                }
            });
            assert_eq!(
                records(&plain(&db)).len(),
                MIGRATIONS.len(),
                "round {round}"
            );
        }
    }
}
