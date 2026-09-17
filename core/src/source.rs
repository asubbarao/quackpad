//! Where SQL runs, in one of two modes.
//!
//! Both modes start from the same ATTACH, which is setup and not a mode: it
//! makes a named local handle, and the modes differ only in how a query reaches
//! the data through it.
//!
//! - `Local` (catalog mode): statements run as typed in the local DuckDB
//!   session, and an attached database is reached through its catalog,
//!   `pg.public.orders` and so on.
//! - `Passthrough`: the statement text is handed whole to one attached remote
//!   database with its extension's passthrough function (`quack_query_by_name`,
//!   `postgres_query`/`postgres_execute`, `mysql_query`/`mysql_execute`), so the
//!   remote engine parses, plans and runs it. Quack has no choice here: scans
//!   through a 1.5.5 Quack ATTACH do not handle non-`main` schemas and allow
//!   only one remote scan per query.
//!
//! The wrappers take the attached database *name*, which is why passthrough
//! needs the ATTACH as much as catalog mode does, and why an ATTACH can never
//! itself be wrapped: the wrapper's first argument is what the ATTACH creates.

use duckdb::Connection;
use serde::Serialize;

use crate::engine::err_text;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Remote {
    Quack,
    Postgres,
    Mysql,
}

impl Remote {
    fn from_db_type(t: &str) -> Option<Self> {
        match t {
            "quack" => Some(Remote::Quack),
            "postgres" => Some(Remote::Postgres),
            "mysql" => Some(Remote::Mysql),
            _ => None,
        }
    }

    /// Schemas that belong to the remote engine itself.
    pub fn system_schemas(self) -> &'static [&'static str] {
        match self {
            Remote::Quack => &[],
            Remote::Postgres => &["information_schema", "pg_catalog", "pg_toast"],
            Remote::Mysql => &["information_schema", "mysql", "performance_schema", "sys"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Local,
    Passthrough { db: String, kind: Remote },
}

impl Target {
    pub fn quack(db: &str) -> Self {
        Target::Passthrough { db: db.to_string(), kind: Remote::Quack }
    }

    pub fn label(&self) -> String {
        match self {
            Target::Local => "local".into(),
            Target::Passthrough { db, .. } => db.clone(),
        }
    }

    pub fn kind(&self) -> Option<Remote> {
        match self {
            Target::Local => None,
            Target::Passthrough { kind, .. } => Some(*kind),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteDb {
    pub name: String,
    pub kind: Remote,
}

/// Remote databases attached in the local session that support passthrough.
pub fn remote_databases(conn: &Connection) -> Vec<RemoteDb> {
    string_rows(
        conn,
        &Target::Local,
        "SELECT database_name, type FROM duckdb_databases() WHERE NOT internal ORDER BY 1",
    )
    .map(|rows| {
        rows.into_iter()
            .filter_map(|r| {
                let kind = Remote::from_db_type(r[1].as_deref()?)?;
                Some(RemoteDb { name: r[0].clone()?, kind })
            })
            .collect()
    })
    .unwrap_or_default()
}

/// "local", "auto" (first Quack database, else local) or an attached name.
pub fn resolve_target(conn: &Connection, wanted: &str) -> Result<Target, String> {
    let remotes = remote_databases(conn);
    match wanted {
        "local" => Ok(Target::Local),
        "auto" | "" => Ok(remotes
            .into_iter()
            .find(|r| r.kind == Remote::Quack)
            .map_or(Target::Local, |r| Target::Passthrough { db: r.name, kind: r.kind })),
        name => remotes
            .into_iter()
            .find(|r| r.name == name)
            .map(|r| Target::Passthrough { db: r.name, kind: r.kind })
            .ok_or_else(|| format!("{name} is not an attached Quack, Postgres or MySQL database")),
    }
}

pub fn sql_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub(crate) fn first_word(text: &str) -> String {
    strip_leading_comments(text)
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .find(|w| !w.is_empty())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(crate) fn strip_leading_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("--") {
            s = rest.split_once('\n').map_or("", |(_, r)| r);
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map_or("", |(_, r)| r);
        } else {
            return s;
        }
    }
}

/// Whether a statement for Postgres/MySQL returns rows (and so must go through
/// the *_query function rather than *_execute).
pub fn returns_rows(sql: &str) -> bool {
    let w = first_word(sql);
    matches!(w.as_str(), "select" | "with" | "values" | "table" | "show" | "explain" | "describe" | "desc")
        || sql
            .to_ascii_lowercase()
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|t| t == "returning")
}

/// Rewrites one statement so it runs on `target`.
pub fn wrap(target: &Target, sql: &str) -> String {
    match target {
        Target::Local => sql.to_string(),
        Target::Passthrough { db, kind } => {
            let rows = returns_rows(sql);
            let (db, sql) = (sql_string(db), sql_string(sql));
            match (kind, rows) {
                (Remote::Quack, _) => format!("FROM quack_query_by_name({db}, {sql})"),
                (Remote::Postgres, true) => format!("FROM postgres_query({db}, {sql})"),
                (Remote::Postgres, false) => format!("CALL postgres_execute({db}, {sql})"),
                (Remote::Mysql, true) => format!("FROM mysql_query({db}, {sql})"),
                (Remote::Mysql, false) => format!("CALL mysql_execute({db}, {sql})"),
            }
        }
    }
}

/// Rewrites a query that must return rows (catalog lookups, lint checks).
pub fn wrap_query(target: &Target, sql: &str) -> String {
    match target {
        Target::Passthrough { db, kind: Remote::Postgres } => {
            format!("FROM postgres_query({}, {})", sql_string(db), sql_string(sql))
        }
        Target::Passthrough { db, kind: Remote::Mysql } => {
            format!("FROM mysql_query({}, {})", sql_string(db), sql_string(sql))
        }
        _ => wrap(target, sql),
    }
}

const WRAPPER_CONTEXTS: &[&str] = &[
    "from quack_query_by_name(",
    "from postgres_query(",
    "call postgres_execute(",
    "from mysql_query(",
    "call mysql_execute(",
];

/// Strips what DuckDB adds around a passthrough error so the message reads as
/// the remote engine's own, with its `LINE n:` pointing into the statement.
pub fn clean_error(target: &Target, statement: &str, message: String) -> String {
    let Target::Passthrough { kind, .. } = target else { return message };
    let lower = message.to_ascii_lowercase();
    let mut m = message.clone();
    if let Some(i) = WRAPPER_CONTEXTS
        .iter()
        .filter_map(|w| lower.find(&format!("\n\nline 1: {w}")))
        .min()
    {
        m.truncate(i);
    }
    let m = m.trim_end();
    let m = match kind {
        Remote::Quack => m.strip_prefix("Invalid Input Error: ").unwrap_or(m),
        Remote::Postgres | Remote::Mysql => {
            // e.g. `Binder Error: Failed to prepare query "<sql>": ERROR:  <msg>`
            let mut out = m;
            'found: for verb in ["prepare", "execute", "run"] {
                for engine in ["", "MySQL ", "Postgres "] {
                    let needle = format!("Failed to {verb} {engine}query \"{statement}\": ");
                    if let Some(i) = m.find(&needle) {
                        out = &m[i + needle.len()..];
                        break 'found;
                    }
                }
            }
            out
        }
    };
    m.replace("ERROR:  ", "ERROR: ")
}

/// Runs a query whose columns are all VARCHAR on `target` and returns the rows.
pub fn string_rows(conn: &Connection, target: &Target, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
    let wrapped = wrap_query(target, sql);
    let fail = |e: duckdb::Error| clean_error(target, sql, err_text(e));
    let mut stmt = conn.prepare(&wrapped).map_err(fail)?;
    let mut rows = stmt.query([]).map_err(fail)?;
    let n = rows.as_ref().map(|s| s.column_count()).unwrap_or(0);
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(fail)? {
        let mut v = Vec::with_capacity(n);
        for i in 0..n {
            let value: duckdb::types::Value = row.get(i).map_err(err_text)?;
            v.push(value_text(value));
        }
        out.push(v);
    }
    Ok(out)
}

fn value_text(v: duckdb::types::Value) -> Option<String> {
    use duckdb::types::Value::*;
    Some(match v {
        Null => return None,
        Text(s) => s,
        Boolean(b) => b.to_string(),
        TinyInt(x) => x.to_string(),
        SmallInt(x) => x.to_string(),
        Int(x) => x.to_string(),
        BigInt(x) => x.to_string(),
        HugeInt(x) => x.to_string(),
        UTinyInt(x) => x.to_string(),
        USmallInt(x) => x.to_string(),
        UInt(x) => x.to_string(),
        UBigInt(x) => x.to_string(),
        Float(x) => x.to_string(),
        Double(x) => x.to_string(),
        Decimal(x) => x.to_string(),
        Blob(b) => String::from_utf8_lossy(&b).into_owned(),
        other => format!("{other:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_escapes() {
        let t = Target::quack("re'mote");
        assert_eq!(wrap(&t, "select 'x'"), "FROM quack_query_by_name('re''mote', 'select ''x''')");
        assert_eq!(wrap(&Target::Local, "select 1"), "select 1");
        let pg = Target::Passthrough { db: "pg".into(), kind: Remote::Postgres };
        assert_eq!(wrap(&pg, "select 1"), "FROM postgres_query('pg', 'select 1')");
        assert_eq!(wrap(&pg, "-- c\nwith x as (select 1) select * from x"), "FROM postgres_query('pg', '-- c\nwith x as (select 1) select * from x')");
        assert_eq!(wrap(&pg, "create table t(x int)"), "CALL postgres_execute('pg', 'create table t(x int)')");
        assert_eq!(wrap(&pg, "insert into t values (1) returning x"), "FROM postgres_query('pg', 'insert into t values (1) returning x')");
        let my = Target::Passthrough { db: "my".into(), kind: Remote::Mysql };
        assert_eq!(wrap(&my, "show tables"), "FROM mysql_query('my', 'show tables')");
        assert_eq!(wrap(&my, "delete from t"), "CALL mysql_execute('my', 'delete from t')");
        assert_eq!(wrap_query(&my, "create table t(x int)"), "FROM mysql_query('my', 'create table t(x int)')");
    }

    #[test]
    fn strips_wrapper_context() {
        let t = Target::quack("remote");
        let raw = "Invalid Input Error: Referenced column \"nope\" not found in FROM clause!\n\nLINE 1: select nope from events\n               ^\n\nLINE 1: FROM quack_query_by_name('remote', 'select nope from events')\n             ^".to_string();
        assert_eq!(
            clean_error(&t, "select nope from events", raw),
            "Referenced column \"nope\" not found in FROM clause!\n\nLINE 1: select nope from events\n               ^"
        );
        assert_eq!(clean_error(&Target::Local, "", "x".into()), "x");

        let pg = Target::Passthrough { db: "pg".into(), kind: Remote::Postgres };
        let my = Target::Passthrough { db: "my".into(), kind: Remote::Mysql };
        let raw = "IO Error: Failed to prepare MySQL query \"select nope from t\": Unknown column 'nope' in 'SELECT'\n\n\nLINE 1: from mysql_query('my', 'select nope from t')\n             ^".to_string();
        assert_eq!(clean_error(&my, "select nope from t", raw), "Unknown column 'nope' in 'SELECT'");

        let raw = "Binder Error: Failed to prepare query \"select nope from customers\": ERROR:  column \"nope\" does not exist\nLINE 1: select nope from customers\n               ^\nHINT:  Perhaps you meant to reference the column \"customers.name\".\n\n\nLINE 1: from postgres_query('pg', 'select nope from customers')\n          ^".to_string();
        assert_eq!(
            clean_error(&pg, "select nope from customers", raw),
            "ERROR: column \"nope\" does not exist\nLINE 1: select nope from customers\n               ^\nHINT:  Perhaps you meant to reference the column \"customers.name\"."
        );
    }

    #[test]
    fn statement_kinds() {
        assert!(returns_rows("SELECT 1"));
        assert!(returns_rows("/* x */ values (1)"));
        assert!(!returns_rows("update t set x = 1"));
        assert!(returns_rows("update t set x = 1 returning *"));
        assert!(!returns_rows("create table returning_things(x int)"));
    }
}
