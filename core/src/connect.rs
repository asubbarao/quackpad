//! Building the SQL that attaches a database.
//!
//! Connecting is the friction point in every SQL GUI, so Quackpad treats it as
//! one call with a few named fields rather than ATTACH statements typed by
//! hand. The SQL is emitted rather than executed here so the same statements
//! can be run in the live session and appended to the startup file, which is
//! what makes a connection survive the next launch.
//!
//! Everything is idempotent: secrets are CREATE OR REPLACE and attachments are
//! ATTACH IF NOT EXISTS, so re-running the startup SQL after a reconnect is not
//! an error.

use serde::{Deserialize, Serialize};

use crate::source::sql_string;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectSpec {
    /// Alias the database gets in the session, e.g. `dev`.
    pub name: String,
    /// quack, postgres, mysql, sqlite or duckdb.
    pub kind: String,
    /// Connection string or path, e.g. `quack:localhost:9494`.
    pub dsn: String,
    /// Bearer token, for kinds that authenticate with one (quack).
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub read_only: bool,
}

/// Quotes an identifier for DuckDB. Always quoted, so reserved words and names
/// with spaces work without the caller checking.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The extension a kind needs loaded, if any.
fn extension_for(kind: &str) -> Option<&'static str> {
    match kind {
        "quack" => Some("quack"),
        "postgres" => Some("postgres"),
        "mysql" => Some("mysql"),
        "sqlite" => Some("sqlite"),
        _ => None,
    }
}

/// The statements that attach `spec`, in the order they must run.
pub fn connect_sql(spec: &ConnectSpec) -> Result<Vec<String>, String> {
    if spec.name.trim().is_empty() {
        return Err("connection needs a name".into());
    }
    if spec.dsn.trim().is_empty() {
        return Err("connection needs a dsn".into());
    }
    let kind = spec.kind.trim().to_lowercase();
    if !matches!(kind.as_str(), "quack" | "postgres" | "mysql" | "sqlite" | "duckdb") {
        return Err(format!("unknown connection kind {}", spec.kind));
    }

    let mut out = Vec::new();
    if let Some(ext) = extension_for(&kind) {
        out.push(format!("LOAD {ext}"));
    }

    // Quack authenticates with a secret scoped to the server, so two servers
    // can be attached at once without their tokens colliding.
    if kind == "quack" {
        let token = spec.token.as_deref().unwrap_or("");
        if token.is_empty() {
            return Err("a quack connection needs a token".into());
        }
        out.push(format!(
            "CREATE OR REPLACE SECRET {} (TYPE quack, TOKEN {}, SCOPE {})",
            quote_ident(&format!("{}_quackpad", spec.name)),
            sql_string(token),
            sql_string(&spec.dsn),
        ));
    }

    let mut options: Vec<String> = Vec::new();
    if kind != "duckdb" {
        options.push(format!("TYPE {kind}"));
    }
    if spec.read_only {
        options.push("READ_ONLY".into());
    }
    let tail = if options.is_empty() { String::new() } else { format!(" ({})", options.join(", ")) };
    out.push(format!(
        "ATTACH IF NOT EXISTS {} AS {}{tail}",
        sql_string(&spec.dsn),
        quote_ident(&spec.name)
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: &str) -> ConnectSpec {
        ConnectSpec {
            name: "dev".into(),
            kind: kind.into(),
            dsn: "quack:localhost:9494".into(),
            token: Some("t0ken".into()),
            read_only: false,
        }
    }

    #[test]
    fn quack_loads_creates_a_scoped_secret_and_attaches() {
        assert_eq!(
            connect_sql(&spec("quack")).unwrap(),
            vec![
                "LOAD quack".to_string(),
                "CREATE OR REPLACE SECRET \"dev_quackpad\" (TYPE quack, TOKEN 't0ken', SCOPE 'quack:localhost:9494')".into(),
                "ATTACH IF NOT EXISTS 'quack:localhost:9494' AS \"dev\" (TYPE quack)".into(),
            ]
        );
    }

    #[test]
    fn postgres_needs_no_secret_and_honours_read_only() {
        let s = ConnectSpec {
            name: "pg".into(),
            kind: "postgres".into(),
            dsn: "postgresql://h/db".into(),
            token: None,
            read_only: true,
        };
        assert_eq!(
            connect_sql(&s).unwrap(),
            vec![
                "LOAD postgres".to_string(),
                "ATTACH IF NOT EXISTS 'postgresql://h/db' AS \"pg\" (TYPE postgres, READ_ONLY)".into(),
            ]
        );
    }

    #[test]
    fn a_plain_duckdb_file_gets_no_type_and_no_extension() {
        let s = ConnectSpec {
            name: "f".into(),
            kind: "duckdb".into(),
            dsn: "/tmp/a.duckdb".into(),
            token: None,
            read_only: false,
        };
        assert_eq!(connect_sql(&s).unwrap(), vec!["ATTACH IF NOT EXISTS '/tmp/a.duckdb' AS \"f\"".to_string()]);
    }

    #[test]
    fn quotes_in_names_tokens_and_paths_cannot_break_out() {
        let s = ConnectSpec {
            name: "we\"ird".into(),
            kind: "quack".into(),
            dsn: "quack:h'x".into(),
            token: Some("a'b".into()),
            read_only: false,
        };
        let sql = connect_sql(&s).unwrap();
        assert!(sql[1].contains("TOKEN 'a''b'"), "{}", sql[1]);
        assert!(sql[1].contains("SCOPE 'quack:h''x'"), "{}", sql[1]);
        assert!(sql[2].contains("AS \"we\"\"ird\""), "{}", sql[2]);
    }

    #[test]
    fn missing_pieces_are_reported_rather_than_emitted() {
        let mut s = spec("quack");
        s.token = None;
        assert!(connect_sql(&s).unwrap_err().contains("token"));

        let mut s = spec("postgres");
        s.name = "  ".into();
        assert!(connect_sql(&s).unwrap_err().contains("name"));

        assert!(connect_sql(&spec("oracle")).unwrap_err().contains("oracle"));
    }
}
