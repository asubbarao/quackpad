//! The pad: this session's page, runs and messages as DuckLake rows, served to
//! agents by quackapi from this same process.
//!
//! On start the session runs `sql/pad.sql` (tables, views) and
//! `sql/pad_routes.sql` (the `/pad/*` and `/sql` routes), opens this person's
//! console, and calls `quackapi_serve`. Nothing else listens: an agent reads
//! and writes the pad through those routes, and `Pad` below is how the app
//! itself writes, on a cloned connection so a long query never blocks a save.

use duckdb::{params, Connection};

use crate::engine::RunResponse;

pub const PAD_SQL: &str = include_str!("../../sql/pad.sql");
pub const PAD_ROUTES_SQL: &str = include_str!("../../sql/pad_routes.sql");

/// The literals `pad.sql` ships with; `setup_sql` swaps them for the configured paths.
const DEFAULT_CATALOG: &str = "ducklake:~/.duck/pad.ducklake";
const DEFAULT_DATA_PATH: &str = "'~/.duck/pad_data/'";

#[derive(Debug, Clone)]
pub struct PadConfig {
    /// Port for `quackapi_serve`; loopback only.
    pub port: u16,
    /// This person's console, e.g. `human:alok`.
    pub console_id: String,
    pub owner: String,
    /// DuckLake metadata file.
    pub catalog_path: String,
    /// DuckLake data directory (trailing slash).
    pub data_path: String,
    /// quackapi lowers `memory_limit` to 256MB unless told otherwise; the app
    /// passes its own current limit so the editor's queries keep it.
    pub memory_limit: String,
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Everything the session runs to bring the pad up, in order.
pub fn setup_sql(cfg: &PadConfig) -> String {
    let pad = PAD_SQL
        .replace(DEFAULT_CATALOG, &format!("ducklake:{}", cfg.catalog_path.replace('\'', "''")))
        .replace(DEFAULT_DATA_PATH, &quote(&cfg.data_path));
    format!(
        "{pad}\n{routes}\n\
         INSERT INTO pad.consoles\n\
         SELECT {console}, 'human', NULL, {owner}, 'pad', 'blank', 'local', now(), NULL\n\
         WHERE NOT EXISTS (SELECT 1 FROM pad.consoles WHERE console_id = {console});\n\
         SELECT listen_url FROM quackapi_serve({port}, host := '127.0.0.1', \
         preserve_insertion_order := true, memory_limit := {mem});\n",
        routes = PAD_ROUTES_SQL,
        console = quote(&cfg.console_id),
        owner = quote(&cfg.owner),
        port = cfg.port,
        mem = quote(&cfg.memory_limit),
    )
}

/// Releases the port and the catalog so a new session can take them.
pub const STOP_SQL: &str = "SELECT * FROM quackapi_stop();\nDETACH DATABASE IF EXISTS pad;\n";

/// A page version as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Version {
    pub version: i64,
    pub page: String,
    pub saved_by: String,
}

pub struct Pad {
    conn: Connection,
    console: String,
}

impl Pad {
    pub fn new(conn: Connection, console: &str) -> Self {
        Self { conn, console: console.to_string() }
    }

    pub fn console(&self) -> &str {
        &self.console
    }

    /// Saves `page` as the next version, as one signed snapshot.
    pub fn save(&self, page: &str, reason: &str) -> duckdb::Result<i64> {
        self.conn.execute_batch("BEGIN")?;
        let result = (|| {
            self.conn.execute(
                "CALL ducklake_set_commit_message('pad', ?, ?)",
                params![self.console, format!("{reason}: page")],
            )?;
            self.conn.execute(
                "INSERT INTO pad.versions \
                 SELECT ?, coalesce(max(version), 0) + 1, ?, ?, ?, now() \
                 FROM pad.versions WHERE console_id = ?",
                params![self.console, page, reason, self.console, self.console],
            )?;
            self.conn.query_row(
                "SELECT max(version) FROM pad.versions WHERE console_id = ?",
                params![self.console],
                |r| r.get::<_, i64>(0),
            )
        })();
        match result {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Records one Cmd+Enter. `error` NULL means it worked; that row is how an
    /// agent learns the person's query failed.
    pub fn record_run(&self, version: i64, sql: &str, resp: &RunResponse) -> duckdb::Result<()> {
        let (stmt_index, error) = match &resp.error {
            Some(e) => (e.statement_index, Some(e.message.clone())),
            None => (resp.executed.saturating_sub(1), None),
        };
        let row_count = resp.result.as_ref().filter(|_| error.is_none()).map(|r| r.row_count as i64);
        let columns = resp.result.as_ref().map(|r| {
            serde_json::to_string(&r.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>()).unwrap_or_default()
        });
        self.conn.execute(
            "INSERT INTO pad.runs \
             SELECT uuidv7()::VARCHAR, ?, ?, ?, ?, ?, ?, now(), ?, ?, ?::JSON::VARCHAR[], ?",
            params![
                self.console,
                version,
                stmt_index as i64,
                sql,
                resp.target,
                self.console,
                resp.elapsed_ms.round() as i64,
                row_count,
                columns,
                error
            ],
        )?;
        Ok(())
    }

    /// The newest version of this console's page, whoever wrote it.
    pub fn latest(&self) -> duckdb::Result<Option<Version>> {
        let mut stmt = self.conn.prepare(
            "SELECT version, page, saved_by FROM pad.versions \
             WHERE console_id = ? ORDER BY version DESC LIMIT 1",
        )?;
        let mut rows = stmt.query(params![self.console])?;
        match rows.next()? {
            Some(r) => Ok(Some(Version { version: r.get(0)?, page: r.get(1)?, saved_by: r.get(2)? })),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn installed(conn: &Connection, ext: &str) -> bool {
        conn.query_row(
            "SELECT count(*) FROM duckdb_extensions() WHERE extension_name = ? AND installed",
            params![ext],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    fn http(port: u16, method: &str, path: &str, body: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn pad_serves_its_own_routes() {
        let engine = Engine::open_in_memory().unwrap();
        for ext in ["quackapi", "ducklake"] {
            if !installed(engine.connection(), ext) {
                eprintln!("{ext} extension not installed; skipping");
                return;
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let cfg = PadConfig {
            port: 29390,
            console_id: "human:test".into(),
            owner: "test".into(),
            catalog_path: dir.path().join("pad.ducklake").display().to_string(),
            data_path: format!("{}/data/", dir.path().display()),
            memory_limit: "2GB".into(),
        };
        let up = engine.run(&setup_sql(&cfg), 10);
        assert!(up.error.is_none(), "setup failed: {:?}", up.error);
        let url = up.result.as_ref().and_then(|r| r.rows.first()).and_then(|row| row[0].clone());
        assert_eq!(url.as_deref(), Some("http://127.0.0.1:29390"));

        // quackapi must not have clobbered the editor's memory limit
        let mem: String = engine
            .connection()
            .query_row("SELECT current_setting('memory_limit')", [], |r| r.get(0))
            .unwrap();
        assert_ne!(mem, "256.0 MiB", "quackapi lowered memory_limit");

        let pad = Pad::new(engine.connection().try_clone().unwrap(), &cfg.console_id);
        let v1 = pad.save("select 1;\n--# count the tables", "edit").unwrap();
        assert_eq!(v1, 1);
        let ran = engine.run("select 1", 10);
        pad.record_run(v1, "select 1", &ran).unwrap();
        let bad = engine.run("select * from nope", 10);
        pad.record_run(v1, "select * from nope", &bad).unwrap();

        // an agent reads the page and its open work over HTTP
        let page = http(cfg.port, "GET", "/pad/page/human:test", "");
        assert!(page.contains("200 OK") && page.contains("count the tables"), "{page}");
        let work = http(cfg.port, "GET", "/pad/work/human:test", "");
        assert!(work.contains("count the tables"), "{work}");
        let failures = http(cfg.port, "GET", "/pad/failures/human:test", "");
        assert!(failures.contains("nope"), "{failures}");

        // an agent writes a new version; the app sees it as someone else's
        let saved = http(
            cfg.port,
            "POST",
            "/pad/save",
            r#"{"console_id":"human:test","page":"select 1;\n--# ✅ claude:x · done","reason":"ack","saved_by":"claude:x"}"#,
        );
        assert!(saved.contains("201"), "{saved}");
        let latest = pad.latest().unwrap().unwrap();
        assert_eq!((latest.version, latest.saved_by.as_str()), (2, "claude:x"));

        // /sql answers a SELECT as NDJSON
        let sql = http(cfg.port, "POST", "/sql", r#"{"q":"SELECT count(*) AS n FROM pad.runs"}"#);
        assert!(sql.contains(r#"{"n":2}"#), "{sql}");

        let down = engine.run(STOP_SQL, 10);
        assert!(down.error.is_none(), "stop failed: {:?}", down.error);
        assert!(TcpStream::connect(("127.0.0.1", cfg.port)).is_err(), "port still open");
    }
}
