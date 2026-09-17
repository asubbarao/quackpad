//! Column statistics the engines already keep, used to rank completions:
//! DuckDB's `stats()` (approximate distinct count, min/max, nulls — read from
//! table metadata, one row scanned), Postgres' `pg_stats` and MySQL's index
//! cardinality.

use std::sync::OnceLock;

use duckdb::Connection;
use regex::Regex;
use serde::Serialize;

use crate::source::{remote_databases, string_rows, Remote, Target};

#[derive(Debug, Serialize, Clone, Default, PartialEq)]
pub struct ColumnStats {
    pub name: String,
    pub distinct: Option<f64>,
    pub has_nulls: Option<bool>,
    pub min: Option<String>,
    pub max: Option<String>,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct TableStats {
    pub rows: Option<f64>,
    pub columns: Vec<ColumnStats>,
}

const MAX_COLUMNS: usize = 200;

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Statistics for one table as the catalog names it (`database` is the
/// attached name in catalog mode, the remote's own name in passthrough mode).
pub fn table_stats(
    conn: &Connection,
    target: &Target,
    database: &str,
    schema: &str,
    table: &str,
    columns: &[String],
) -> Result<TableStats, String> {
    let columns = &columns[..columns.len().min(MAX_COLUMNS)];
    // Work out which engine owns the table and how it names it.
    let (engine, qualified_db) = match target {
        Target::Passthrough { .. } => (target.clone(), None),
        Target::Local => match remote_databases(conn).into_iter().find(|r| r.name == database) {
            Some(r) => (Target::Passthrough { db: r.name, kind: r.kind }, None),
            None => (Target::Local, Some(database)),
        },
    };
    match engine.kind() {
        None | Some(Remote::Quack) => duckdb_stats(conn, &engine, qualified_db, schema, table, columns),
        Some(Remote::Postgres) => postgres_stats(conn, &engine, schema, table),
        Some(Remote::Mysql) => mysql_stats(conn, &engine, schema, table),
    }
}

fn stat_re() -> &'static [Regex; 3] {
    static RE: OnceLock<[Regex; 3]> = OnceLock::new();
    RE.get_or_init(|| {
        [
            Regex::new(r"\[Approx Unique: (\d+)\]").unwrap(),
            Regex::new(r"Has Null: (true|false)").unwrap(),
            Regex::new(r"^\[Min: (.*?), Max: (.*?)(?:, Has Unicode: .*)?\]\[").unwrap(),
        ]
    })
}

pub(crate) fn parse_duckdb_stats(name: &str, text: &str) -> ColumnStats {
    let [unique, nulls, minmax] = stat_re();
    let mm = minmax.captures(text);
    ColumnStats {
        name: name.to_string(),
        distinct: unique.captures(text).and_then(|c| c[1].parse().ok()),
        has_nulls: nulls.captures(text).map(|c| &c[1] == "true"),
        min: mm.as_ref().map(|c| c[1].to_string()),
        max: mm.as_ref().map(|c| c[2].to_string()),
    }
}

fn duckdb_stats(
    conn: &Connection,
    engine: &Target,
    database: Option<&str>,
    schema: &str,
    table: &str,
    columns: &[String],
) -> Result<TableStats, String> {
    let from = match database {
        Some(db) => format!("{}.{}.{}", quote(db), quote(schema), quote(table)),
        None => format!("{}.{}", quote(schema), quote(table)),
    };
    let rows_sql = format!(
        "SELECT estimated_size::VARCHAR FROM duckdb_tables()
         WHERE database_name = {} AND schema_name = {} AND table_name = {}",
        database.map_or_else(|| "current_database()".to_string(), literal),
        literal(schema),
        literal(table)
    );
    let rows = string_rows(conn, engine, &rows_sql)?
        .first()
        .and_then(|r| r[0].as_deref().and_then(|v| v.parse().ok()));
    if columns.is_empty() {
        return Ok(TableStats { rows, columns: vec![] });
    }
    let exprs: Vec<String> = columns.iter().map(|c| format!("stats({})::VARCHAR", quote(c))).collect();
    let sql = format!("SELECT {} FROM {from} LIMIT 1", exprs.join(", "));
    let found = string_rows(conn, engine, &sql)?;
    let columns = match found.first() {
        Some(r) => columns
            .iter()
            .zip(r)
            .map(|(name, text)| parse_duckdb_stats(name, text.as_deref().unwrap_or("")))
            .collect(),
        // Empty table: nothing to learn beyond the row count.
        None => vec![],
    };
    Ok(TableStats { rows, columns })
}

fn postgres_stats(conn: &Connection, engine: &Target, schema: &str, table: &str) -> Result<TableStats, String> {
    let rows_sql = format!(
        "SELECT CASE WHEN c.reltuples >= 0 THEN c.reltuples::text END AS est FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relname = {}",
        literal(schema),
        literal(table)
    );
    let rows: Option<f64> = string_rows(conn, engine, &rows_sql)?
        .first()
        .and_then(|r| r[0].as_deref().and_then(|v| v.parse().ok()));
    let sql = format!(
        "SELECT attname::text AS col, n_distinct::text AS nd, null_frac::text AS nf FROM pg_stats
         WHERE schemaname = {} AND tablename = {}",
        literal(schema),
        literal(table)
    );
    let columns = string_rows(conn, engine, &sql)?
        .into_iter()
        .map(|r| {
            // Negative n_distinct is a fraction of the row count.
            let nd: Option<f64> = r[1].as_deref().and_then(|v| v.parse().ok());
            let distinct = nd.and_then(|d| if d >= 0.0 { Some(d) } else { rows.map(|n| -d * n) });
            ColumnStats {
                name: r[0].clone().unwrap_or_default(),
                distinct,
                has_nulls: r[2].as_deref().and_then(|v| v.parse::<f64>().ok()).map(|f| f > 0.0),
                min: None,
                max: None,
            }
        })
        .collect();
    Ok(TableStats { rows, columns })
}

fn mysql_stats(conn: &Connection, engine: &Target, schema: &str, table: &str) -> Result<TableStats, String> {
    let rows_sql = format!(
        "SELECT CAST(TABLE_ROWS AS CHAR) FROM information_schema.TABLES WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {}",
        literal(schema),
        literal(table)
    );
    let rows = string_rows(conn, engine, &rows_sql)?
        .first()
        .and_then(|r| r[0].as_deref().and_then(|v| v.parse().ok()));
    let sql = format!(
        "SELECT COLUMN_NAME AS col, CAST(MAX(CARDINALITY) AS CHAR) AS card FROM information_schema.STATISTICS
         WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} GROUP BY COLUMN_NAME",
        literal(schema),
        literal(table)
    );
    let columns = string_rows(conn, engine, &sql)?
        .into_iter()
        .map(|r| ColumnStats {
            name: r[0].clone().unwrap_or_default(),
            distinct: r[1].as_deref().and_then(|v| v.parse().ok()),
            ..Default::default()
        })
        .collect();
    Ok(TableStats { rows, columns })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;

    #[test]
    fn parses_duckdb_stats_strings() {
        let s = parse_duckdb_stats(
            "kind",
            "[Min: a, b, Max: z, Has Unicode: false, Max String Length: 1][Has Null: true, Has No Null: true][Approx Unique: 7]",
        );
        assert_eq!(s.distinct, Some(7.0));
        assert_eq!(s.has_nulls, Some(true));
        assert_eq!(s.min.as_deref(), Some("a, b"));
        assert_eq!(s.max.as_deref(), Some("z"));
        let s = parse_duckdb_stats("x", "[Min: 1, Max: 9][Has Null: false, Has No Null: true][Approx Unique: 9]");
        assert_eq!((s.min.as_deref(), s.max.as_deref(), s.has_nulls), (Some("1"), Some("9"), Some(false)));
    }

    #[test]
    fn local_table_stats() {
        let e = Engine::open_in_memory().unwrap();
        e.connection()
            .execute_batch(
                "create schema s; create table s.ev as
                 select range as id, (range % 7)::varchar as kind, 'user_' || (range % 500) as user_id,
                        case when range % 10 = 0 then null else range end as maybe
                 from range(20000)",
            )
            .unwrap();
        let cols: Vec<String> = ["id", "kind", "user_id", "maybe"].iter().map(|s| s.to_string()).collect();
        let st = table_stats(e.connection(), &Target::Local, "memory", "s", "ev", &cols).unwrap();
        assert_eq!(st.rows, Some(20000.0));
        let by = |n: &str| st.columns.iter().find(|c| c.name == n).unwrap().clone();
        assert_eq!(by("kind").distinct, Some(7.0));
        assert!(by("id").distinct.unwrap() > 15000.0);
        let users = by("user_id").distinct.unwrap();
        assert!((300.0..800.0).contains(&users), "{users}");
        assert_eq!(by("maybe").has_nulls, Some(true));
        assert_eq!(by("id").has_nulls, Some(false));

        e.connection().execute_batch("create table empty_t(x int)").unwrap();
        let st = table_stats(e.connection(), &Target::Local, "memory", "main", "empty_t", &["x".into()]).unwrap();
        assert_eq!(st.rows, Some(0.0));
        assert!(st.columns.is_empty());
    }
}
