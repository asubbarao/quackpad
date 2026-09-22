//! The pad's state: which files are open, what ran, what was kept.
//!
//! The pad opens a *folder*. Every .sql file in it is a tab, and the file on
//! disk is the page — editing a tab edits the file, saving writes it, and a
//! comment is you typing `--`. Nothing here copies a file into a table.
//!
//! What a file cannot hold lives in a DuckLake catalog (`sql/pad.sql`):
//!   pad.files  a view over the open folder — `open_folder_sql` is the one
//!              statement that changes which folder the pad is looking at
//!   pad.tabs   which files are open, in what order, cursor where
//!   pad.runs   what was executed, from which file and which lines, and what
//!              broke — so a failure points at serve.sql:3, not at "the page"
//!   pad.good_queries  what was worth keeping
//!
//! `Pad` below is how the app writes those rows, on a cloned connection so a
//! long query never blocks a save.

use duckdb::{params, Connection};

use crate::engine::RunResponse;

pub const PAD_SQL: &str = include_str!("../../sql/pad.sql");

/// The literals `pad.sql` ships with; `setup_sql` swaps them for the configured paths.
const DEFAULT_CATALOG: &str = "ducklake:~/.duck/pad.ducklake";
const DEFAULT_DATA_PATH: &str = "'~/.duck/pad_data/'";

#[derive(Debug, Clone)]
pub struct PadConfig {
    /// DuckLake metadata file.
    pub catalog_path: String,
    /// DuckLake data directory (trailing slash).
    pub data_path: String,
    /// The folder to open on start, if the last session had one.
    pub folder: Option<String>,
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Opening a folder is one statement. `read_text` globs at query time, so the
/// view is never stale: a file written into the folder by anyone — an agent, an
/// editor, git — is there on the next SELECT, with nothing re-run.
pub fn open_folder_sql(folder: &str) -> String {
    let glob = format!("{}/**/*.sql", folder.trim_end_matches('/'));
    format!(
        "CREATE OR REPLACE VIEW pad.files AS\n\
         SELECT filename AS path, content, size, last_modified FROM read_text({});\n",
        quote(&glob)
    )
}

/// Everything the session runs to bring the pad up, in order.
pub fn setup_sql(cfg: &PadConfig) -> String {
    let pad = PAD_SQL
        .replace(DEFAULT_CATALOG, &format!("ducklake:{}", cfg.catalog_path.replace('\'', "''")))
        .replace(DEFAULT_DATA_PATH, &quote(&cfg.data_path));
    match &cfg.folder {
        Some(f) => format!("{pad}\n{}", open_folder_sql(f)),
        None => pad,
    }
}

/// Releases the catalog so a new session can take it.
pub const STOP_SQL: &str = "DETACH DATABASE IF EXISTS pad;\n";

/// An open tab: a file, where it sits in the strip, and where the cursor was.
#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    pub path: String,
    pub name: String,
    pub position: i32,
    pub cursor_line: i32,
    pub cursor_col: i32,
    /// The tab is open but the file is no longer on disk.
    pub missing: bool,
}

pub struct Pad {
    conn: Connection,
    who: String,
}

impl Pad {
    pub fn new(conn: Connection, who: &str) -> Self {
        Self { conn, who: who.to_string() }
    }

    /// Points the pad at a folder. One statement, and every reader — the app and
    /// any agent on this catalog — follows.
    pub fn open_folder(&self, folder: &str) -> duckdb::Result<()> {
        self.conn.execute_batch(&open_folder_sql(folder))
    }

    /// Opens a tab on a file. Idempotent: a file already open keeps its place.
    pub fn open_tab(&self, path: &str, folder: &str) -> duckdb::Result<()> {
        self.conn.execute(
            "INSERT INTO pad.tabs \
             SELECT ?, ?, (SELECT coalesce(max(position), 0) + 1 FROM pad.tabs WHERE closed_at IS NULL), \
                    1, 1, false, now(), NULL \
             WHERE NOT EXISTS (SELECT 1 FROM pad.tabs WHERE path = ? AND closed_at IS NULL)",
            params![path, folder, path],
        )?;
        Ok(())
    }

    pub fn close_tab(&self, path: &str) -> duckdb::Result<()> {
        self.conn.execute(
            "UPDATE pad.tabs SET closed_at = now() WHERE path = ? AND closed_at IS NULL",
            params![path],
        )?;
        Ok(())
    }

    /// Remembers where you were, so reopening the file puts you back.
    pub fn set_cursor(&self, path: &str, line: i32, col: i32) -> duckdb::Result<()> {
        self.conn.execute(
            "UPDATE pad.tabs SET cursor_line = ?, cursor_col = ? WHERE path = ? AND closed_at IS NULL",
            params![line, col, path],
        )?;
        Ok(())
    }

    /// The tab strip, in order, with files that have gone missing flagged
    /// rather than quietly dropped.
    pub fn tabs(&self) -> duckdb::Result<Vec<Tab>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, name, position, cursor_line, cursor_col, missing FROM pad.open ORDER BY position",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Tab {
                path: r.get(0)?,
                name: r.get(1)?,
                position: r.get(2)?,
                cursor_line: r.get(3)?,
                cursor_col: r.get(4)?,
                missing: r.get(5)?,
            })
        })?;
        rows.collect()
    }

    /// Records one Cmd+Enter. `error` NULL means it worked. `line_from`/`line_to`
    /// are where in the file the statement came from, so a failure highlights the
    /// statement rather than the file.
    pub fn record_run(
        &self,
        path: Option<&str>,
        line_from: Option<i32>,
        line_to: Option<i32>,
        sql: &str,
        resp: &RunResponse,
    ) -> duckdb::Result<String> {
        let error = resp.error.as_ref().map(|e| e.message.clone());
        let row_count = resp.result.as_ref().filter(|_| error.is_none()).map(|r| r.row_count as i64);
        let columns = resp.result.as_ref().map(|r| {
            serde_json::to_string(&r.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        });
        // DuckLake does not support INSERT … RETURNING, so the id is minted first
        // and handed back: Ctrl+S needs it to tie a kept statement to its run.
        let run_id: String = self.conn.query_row("SELECT uuidv7()::VARCHAR", [], |r| r.get(0))?;
        self.conn.execute(
            "INSERT INTO pad.runs \
             SELECT ?, ?, ?, ?, ?, ?, ?, now(), ?, ?, ?::JSON::VARCHAR[], ?",
            params![
                run_id,
                path,
                line_from,
                line_to,
                sql,
                resp.target,
                self.who,
                resp.elapsed_ms.round() as i64,
                row_count,
                columns,
                error
            ],
        )?;
        Ok(run_id)
    }

    /// Ctrl+S on a statement: keep it, with the run that proved it.
    pub fn keep(
        &self,
        path: Option<&str>,
        run_id: Option<&str>,
        sql: &str,
        note: &str,
        tags_json: &str,
    ) -> duckdb::Result<()> {
        self.conn.execute(
            "INSERT INTO pad.good_queries \
             SELECT uuidv7()::VARCHAR, NULL, ?, ?, ?, ?, ?::JSON::VARCHAR[], ?, now(), false",
            params![path, run_id, sql, note, tags_json, self.who],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;

    fn installed(conn: &Connection, ext: &str) -> bool {
        conn.query_row(
            "SELECT count(*) FROM duckdb_extensions() WHERE extension_name = ? AND installed",
            params![ext],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    /// The whole shape, on a real catalog and a real folder: open it, open tabs,
    /// run something out of a file, break something, keep the good one.
    #[test]
    fn a_folder_of_files_is_the_pad() {
        let engine = Engine::open_in_memory().unwrap();
        if !installed(engine.connection(), "ducklake") {
            eprintln!("ducklake extension not installed; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sql");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        let serve = folder.join("serve.sql");
        std::fs::write(&serve, "SELECT 1 AS one;\nSELECT * FROM nope;\n").unwrap();
        std::fs::write(folder.join("sub/bundle.sql"), "SELECT 2;\n").unwrap();

        let cfg = PadConfig {
            catalog_path: dir.path().join("pad.ducklake").display().to_string(),
            data_path: format!("{}/data/", dir.path().display()),
            folder: Some(folder.display().to_string()),
        };
        let up = engine.run(&setup_sql(&cfg), 10);
        assert!(up.error.is_none(), "setup failed: {:?}", up.error);

        let pad = Pad::new(engine.connection().try_clone().unwrap(), "human:test");
        let serve = serve.display().to_string();

        // the folder is a view, not a copy: both files, the nested one included
        let files: i64 = engine
            .connection()
            .query_row("SELECT count(*) FROM pad.files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(files, 2);

        // tabs, and opening the same file twice does not open a second one
        pad.open_tab(&serve, &cfg.folder.clone().unwrap()).unwrap();
        pad.open_tab(&serve, &cfg.folder.clone().unwrap()).unwrap();
        pad.set_cursor(&serve, 2, 8).unwrap();
        let tabs = pad.tabs().unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!((tabs[0].name.as_str(), tabs[0].cursor_line, tabs[0].missing), ("serve.sql", 2, false));

        // a run out of the file, and one that breaks, both pointing at lines
        let ok = engine.run("SELECT 1 AS one", 10);
        let run_id = pad.record_run(Some(&serve), Some(1), Some(1), "SELECT 1 AS one", &ok).unwrap();
        let bad = engine.run("SELECT * FROM nope", 10);
        pad.record_run(Some(&serve), Some(2), Some(2), "SELECT * FROM nope", &bad).unwrap();

        let (path, line, err): (String, i32, String) = engine
            .connection()
            .query_row("SELECT path, line_from, error FROM pad.failures", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!((path.as_str(), line), (serve.as_str(), 2));
        assert!(err.contains("nope"), "{err}");

        // coverage: two runs from this file, one of them failed
        let (runs, failed): (i64, i64) = engine
            .connection()
            .query_row(
                "SELECT runs, failed FROM pad.file_runs WHERE path = ?",
                params![serve],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((runs, failed), (2, 1));

        // keep the one that worked, tied to the run that proved it
        pad.keep(Some(&serve), Some(&run_id), "SELECT 1 AS one", "the simplest thing", "[]").unwrap();
        let (note, kept_run): (String, String) = engine
            .connection()
            .query_row("SELECT note, run_id FROM pad.good", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((note.as_str(), kept_run), ("the simplest thing", run_id));

        // a file written into the folder by anyone is there on the next SELECT,
        // with nothing re-run
        std::fs::write(folder.join("new.sql"), "SELECT 3;\n").unwrap();
        let after: i64 = engine
            .connection()
            .query_row("SELECT count(*) FROM pad.files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(after, 3);

        // a tab whose file is gone is flagged, not dropped
        std::fs::remove_file(&serve).unwrap();
        let tabs = pad.tabs().unwrap();
        assert_eq!(tabs.len(), 1);
        assert!(tabs[0].missing, "deleted file should show as missing");

        // closing a tab leaves the runs and the kept statement alone
        pad.close_tab(&serve).unwrap();
        assert!(pad.tabs().unwrap().is_empty());
        let runs: i64 = engine
            .connection()
            .query_row("SELECT count(*) FROM pad.runs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(runs, 2);

        let down = engine.run(STOP_SQL, 10);
        assert!(down.error.is_none(), "stop failed: {:?}", down.error);
    }
}
