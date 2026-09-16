//! Where SQL runs, in one of two modes.
//!
//! Both modes start from the same ATTACH, which is setup and not a mode: it
//! makes a named local handle, and the modes differ only in how a query reaches
//! the data through it.
//!
//! **Catalog mode** is `Target::Local`: statements run as typed, and an attached
//! database is reached through its catalog, `pg.public.orders` and so on. This
//! is the ordinary way to use DuckDB and it is what Postgres, MySQL, SQLite and
//! DuckDB files want.
//!
//! **Passthrough mode** is `Target::Remote`: each statement is handed whole to
//! the server that owns the data, wrapped in that database's own execution
//! function, so it is the *server's* parser, planner and session that see it.
//! Quack has no choice here — scans through a Quack ATTACH do not handle
//! non-`main` schemas and allow only one remote table per query — but Postgres
//! and MySQL do, and passthrough is the right mode there whenever the SQL is
//! written for that engine rather than for DuckDB.
//!
//! All three wrappers take `(attached database name, sql)`, so one shape covers
//! them and adding another engine is one line in `passthrough_func`. Taking the
//! name rather than a URI is why passthrough needs the ATTACH as much as
//! catalog mode does, and why an ATTACH can never itself be wrapped: the
//! wrapper's first argument is what the ATTACH creates.

use duckdb::Connection;

use crate::engine::err_text;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Local,
    /// A database attached in the local session whose statements run on the
    /// server that owns it, wrapped in `func`.
    Remote { db: String, func: String },
}

impl Target {
    /// Passthrough to a Quack server.
    pub fn quack(db: impl Into<String>) -> Self {
        Target::Remote { db: db.into(), func: "quack_query_by_name".into() }
    }

    pub fn label(&self) -> String {
        match self {
            Target::Local => "local".into(),
            Target::Remote { db, .. } => db.clone(),
        }
    }
}

/// The function that runs a statement on an attached database of this type, if
/// that type has one. `None` means the database is only reachable in attach
/// mode.
pub fn passthrough_func(db_type: &str) -> Option<&'static str> {
    match db_type {
        "quack" => Some("quack_query_by_name"),
        "postgres" => Some("postgres_query"),
        "mysql" => Some("mysql_query"),
        _ => None,
    }
}

pub fn sql_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Rewrites `sql` (one statement) so it runs on `target`.
pub fn wrap(target: &Target, sql: &str) -> String {
    match target {
        Target::Local => sql.to_string(),
        Target::Remote { db, func } => format!("FROM {func}({}, {})", sql_string(db), sql_string(sql)),
    }
}

/// Removes the error context DuckDB adds for the local wrapper query, leaving
/// the server's own message (whose `LINE n:` refers to the user's statement).
pub fn clean_error(target: &Target, message: String) -> String {
    if let Target::Remote { func, .. } = target {
        if let Some(i) = message.find(&format!("\n\nLINE 1: FROM {func}(")) {
            let mut m = message[..i].to_string();
            if let Some(rest) = m.strip_prefix("Invalid Input Error: ") {
                m = rest.to_string();
            }
            return m;
        }
    }
    message
}

/// Runs a catalog query whose columns are all VARCHAR and returns the rows.
pub fn string_rows(conn: &Connection, target: &Target, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
    let wrapped = wrap(target, sql);
    let mut stmt = conn.prepare(&wrapped).map_err(|e| clean_error(target, err_text(e)))?;
    let mut rows = stmt.query([]).map_err(|e| clean_error(target, err_text(e)))?;
    let n = rows.as_ref().map(|s| s.column_count()).unwrap_or(0);
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(|e| clean_error(target, err_text(e)))? {
        let mut v = Vec::with_capacity(n);
        for i in 0..n {
            v.push(row.get::<_, Option<String>>(i).map_err(err_text)?);
        }
        out.push(v);
    }
    Ok(out)
}

/// Attached databases that can run a statement themselves, as (name, type).
pub fn remote_databases(conn: &Connection) -> Vec<(String, String)> {
    string_rows(
        conn,
        &Target::Local,
        "SELECT database_name, type FROM duckdb_databases()
         WHERE type IN ('quack', 'postgres', 'mysql') ORDER BY 1",
    )
    .map(|rows| {
        rows.into_iter()
            .filter_map(|r| Some((r.first()?.clone()?, r.get(1)?.clone()?)))
            .collect()
    })
    .unwrap_or_default()
}

/// Quack-attached databases, which are the ones that *must* use passthrough.
pub fn quack_databases(conn: &Connection) -> Vec<String> {
    remote_databases(conn).into_iter().filter(|(_, t)| t == "quack").map(|(db, _)| db).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_escapes() {
        let t = Target::quack("re'mote");
        assert_eq!(wrap(&t, "select 'x'"), "FROM quack_query_by_name('re''mote', 'select ''x''')");
        assert_eq!(wrap(&Target::Local, "select 1"), "select 1");
    }

    #[test]
    fn strips_wrapper_context() {
        let t = Target::quack("remote");
        let raw = "Invalid Input Error: Referenced column \"nope\" not found in FROM clause!\n\nLINE 1: select nope from events\n               ^\n\nLINE 1: FROM quack_query_by_name('remote', 'select nope from events')\n             ^".to_string();
        assert_eq!(
            clean_error(&t, raw),
            "Referenced column \"nope\" not found in FROM clause!\n\nLINE 1: select nope from events\n               ^"
        );
        assert_eq!(clean_error(&Target::Local, "x".into()), "x");
    }
}
