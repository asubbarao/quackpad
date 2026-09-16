//! Where SQL runs: the local session, or a Quack server reached through
//! `quack_query_by_name` on a database attached in the local session.
//! Queries go through `quack_query_by_name` rather than the attached catalog
//! because scans through a Quack ATTACH do not yet handle non-`main` schemas or
//! more than one remote table per query.

use duckdb::Connection;

use crate::engine::err_text;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Local,
    /// Name of a Quack-attached database in the local session.
    Quack(String),
}

impl Target {
    pub fn label(&self) -> String {
        match self {
            Target::Local => "local".into(),
            Target::Quack(db) => db.clone(),
        }
    }
}

pub fn sql_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Rewrites `sql` (one statement) so it runs on `target`.
pub fn wrap(target: &Target, sql: &str) -> String {
    match target {
        Target::Local => sql.to_string(),
        Target::Quack(db) => format!("FROM quack_query_by_name({}, {})", sql_string(db), sql_string(sql)),
    }
}

/// Removes the error context DuckDB adds for the local wrapper query, leaving
/// the server's own message (whose `LINE n:` refers to the user's statement).
pub fn clean_error(target: &Target, message: String) -> String {
    if matches!(target, Target::Quack(_)) {
        if let Some(i) = message.find("\n\nLINE 1: FROM quack_query_by_name(") {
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

/// Quack-attached databases in the local session.
pub fn quack_databases(conn: &Connection) -> Vec<String> {
    string_rows(
        conn,
        &Target::Local,
        "SELECT database_name FROM duckdb_databases() WHERE type = 'quack' ORDER BY 1",
    )
    .map(|rows| rows.into_iter().filter_map(|mut r| r.remove(0)).collect())
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_escapes() {
        let t = Target::Quack("re'mote".into());
        assert_eq!(wrap(&t, "select 'x'"), "FROM quack_query_by_name('re''mote', 'select ''x''')");
        assert_eq!(wrap(&Target::Local, "select 1"), "select 1");
    }

    #[test]
    fn strips_wrapper_context() {
        let t = Target::Quack("remote".into());
        let raw = "Invalid Input Error: Referenced column \"nope\" not found in FROM clause!\n\nLINE 1: select nope from events\n               ^\n\nLINE 1: FROM quack_query_by_name('remote', 'select nope from events')\n             ^".to_string();
        assert_eq!(
            clean_error(&t, raw),
            "Referenced column \"nope\" not found in FROM clause!\n\nLINE 1: select nope from events\n               ^"
        );
        assert_eq!(clean_error(&Target::Local, "x".into()), "x");
    }
}
