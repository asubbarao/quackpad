use std::collections::HashSet;

use duckdb::Connection;
use serde::{Deserialize, Serialize};

use crate::source::{quack_databases, string_rows, Target};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct FunctionInfo {
    pub name: String,
    pub kind: String,
    pub params: Vec<String>,
    pub param_types: Vec<String>,
    pub return_type: Option<String>,
    pub varargs: Option<String>,
    pub description: Option<String>,
    pub examples: Vec<String>,
    pub database: Option<String>,
    pub schema: Option<String>,
    /// Set for entries from the extension index (not necessarily loaded).
    #[serde(default)]
    pub extension: Option<String>,
}

impl FunctionInfo {
    pub(crate) fn signature_key(&self) -> String {
        format!("{}|{}|{}|{}", self.name, self.kind, self.param_types.join(","), self.varargs.as_deref().unwrap_or(""))
    }
}

#[derive(Debug, Serialize, Clone)]
pub struct CatalogColumn {
    pub name: String,
    #[serde(rename = "type")]
    pub type_name: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct CatalogTable {
    pub database: String,
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub columns: Vec<CatalogColumn>,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct Catalog {
    /// Where statements run: "local" or the name of a Quack-attached database.
    pub target: String,
    /// Every place statements can be sent to ("local" first).
    pub targets: Vec<String>,
    pub current_database: String,
    pub current_schema: String,
    pub databases: Vec<String>,
    pub tables: Vec<CatalogTable>,
    pub functions: Vec<FunctionInfo>,
    pub keywords: Vec<String>,
    pub types: Vec<String>,
    pub settings: Vec<String>,
    /// Non-fatal problems hit while reading the catalog.
    pub warnings: Vec<String>,
}

// Lists and column sets are flattened with control characters so every
// catalog column is VARCHAR and nothing depends on the json extension.
const ITEM: char = '\u{1f}';
const ROW: char = '\u{1e}';

const FUNCTIONS_SQL: &str = "
    SELECT function_name, function_type,
           array_to_string(list_transform(coalesce(parameters, []), lambda x: chr(31) || coalesce(x, '')), ''),
           array_to_string(list_transform(coalesce(parameter_types, []), lambda x: chr(31) || coalesce(x, '')), ''),
           return_type, varargs, description,
           array_to_string(list_transform(coalesce(examples, []), lambda x: chr(31) || coalesce(x, '')), ''),
           database_name, schema_name
    FROM duckdb_functions()
    WHERE regexp_full_match(function_name, '[A-Za-z_][A-Za-z0-9_]*')
      AND NOT starts_with(function_name, '__')";

const TABLES_SQL: &str = "
    WITH rels AS (
        SELECT database_name, schema_name, table_name AS name, 'table' AS kind FROM duckdb_tables() WHERE NOT internal
        UNION ALL
        SELECT database_name, schema_name, view_name, 'view' FROM duckdb_views() WHERE NOT internal
    )
    SELECT r.database_name, r.schema_name, r.name, r.kind,
           coalesce(string_agg(c.column_name || chr(31) || c.data_type, chr(30) ORDER BY c.column_index), '')
    FROM rels r
    LEFT JOIN duckdb_columns() c
      ON c.database_name = r.database_name AND c.schema_name = r.schema_name AND c.table_name = r.name
    GROUP BY ALL
    ORDER BY ALL";

// Fallback for attached catalogs whose tables do not surface through
// duckdb_tables().
const INFO_SCHEMA_SQL: &str = "
    SELECT c.table_catalog, c.table_schema, c.table_name,
           CASE WHEN t.table_type = 'VIEW' THEN 'view' ELSE 'table' END,
           coalesce(string_agg(c.column_name || chr(31) || c.data_type, chr(30) ORDER BY c.ordinal_position), '')
    FROM information_schema.columns c
    JOIN information_schema.tables t USING (table_catalog, table_schema, table_name)
    WHERE c.table_catalog <> 'system'
    GROUP BY ALL";

pub fn read_functions(conn: &Connection, target: &Target) -> Result<Vec<FunctionInfo>, String> {
    let rows = string_rows(conn, target, FUNCTIONS_SQL)?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let s = |i: usize| r[i].clone();
            FunctionInfo {
                name: s(0).unwrap_or_default(),
                kind: s(1).unwrap_or_default(),
                params: unpack_list(r[2].as_deref().unwrap_or("")),
                param_types: unpack_list(r[3].as_deref().unwrap_or("")),
                return_type: s(4),
                varargs: s(5),
                description: s(6),
                examples: unpack_list(r[7].as_deref().unwrap_or("")),
                database: s(8),
                schema: s(9),
                extension: None,
            }
        })
        .collect())
}

fn unpack_list(s: &str) -> Vec<String> {
    s.split(ITEM).skip(1).map(str::to_string).collect()
}

fn column(conn: &Connection, target: &Target, sql: &str) -> Result<Vec<String>, String> {
    Ok(string_rows(conn, target, sql)?.into_iter().filter_map(|mut r| r.remove(0)).collect())
}

pub fn read_catalog(conn: &Connection, target: &Target) -> Catalog {
    let mut cat = Catalog { target: target.label(), ..Default::default() };
    cat.targets.push("local".into());
    cat.targets.extend(quack_databases(conn));

    let warn = |w: &mut Vec<String>, what: &str, e: String| w.push(format!("{what}: {e}"));

    match string_rows(conn, target, "SELECT current_database(), current_schema()") {
        Ok(rows) => {
            if let Some(r) = rows.into_iter().next() {
                cat.current_database = r[0].clone().unwrap_or_default();
                cat.current_schema = r[1].clone().unwrap_or_default();
            }
        }
        Err(e) => warn(&mut cat.warnings, "current database", e),
    }
    match column(conn, target, "SELECT database_name FROM duckdb_databases() WHERE NOT internal ORDER BY 1") {
        Ok(v) => cat.databases = v,
        Err(e) => warn(&mut cat.warnings, "databases", e),
    }

    let mut seen = HashSet::new();
    for (what, sql) in [("tables", TABLES_SQL), ("information_schema", INFO_SCHEMA_SQL)] {
        match string_rows(conn, target, sql) {
            Ok(rows) => {
                for r in rows {
                    let get = |i: usize| r[i].clone().unwrap_or_default();
                    let (db, schema, name) = (get(0), get(1), get(2));
                    // Quack catalogs are read through quack_query instead.
                    if *target == Target::Local && cat.targets[1..].contains(&db) {
                        continue;
                    }
                    if !seen.insert((db.clone(), schema.clone(), name.clone())) {
                        continue;
                    }
                    let columns = get(4)
                        .split(ROW)
                        .filter(|c| !c.is_empty())
                        .map(|c| {
                            let (n, t) = c.split_once(ITEM).unwrap_or((c, ""));
                            CatalogColumn { name: n.to_string(), type_name: t.to_string() }
                        })
                        .collect();
                    cat.tables.push(CatalogTable { database: db, schema, name, kind: get(3), columns });
                }
            }
            Err(e) => warn(&mut cat.warnings, what, e),
        }
    }

    match read_functions(conn, target) {
        Ok(f) => cat.functions = f,
        Err(e) => warn(&mut cat.warnings, "functions", e),
    }
    let lists = [
        ("keywords", "SELECT DISTINCT keyword_name FROM duckdb_keywords() ORDER BY 1"),
        ("types", "SELECT DISTINCT type_name FROM duckdb_types() ORDER BY 1"),
        ("settings", "SELECT name FROM duckdb_settings() ORDER BY 1"),
    ];
    for (what, sql) in lists {
        match column(conn, target, sql) {
            Ok(v) => match what {
                "keywords" => cat.keywords = v,
                "types" => cat.types = v,
                _ => cat.settings = v,
            },
            Err(e) => warn(&mut cat.warnings, what, e),
        }
    }
    cat
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;

    fn offline(e: &Engine) {
        // The catalog must work without downloading anything.
        e.connection()
            .execute_batch("SET autoinstall_known_extensions = false; SET autoload_known_extensions = false")
            .unwrap();
    }

    #[test]
    fn catalog_has_tables_columns_functions() {
        let e = Engine::open_in_memory().unwrap();
        offline(&e);
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other.duckdb");
        let sql = format!(
            "create schema s; create table s.people(id int, name varchar); create view v as select 1 as one;
             create macro add_one(x) as x + 1;
             attach '{}' as other; create table other.main.things(k bigint);",
            other.display()
        );
        let r = e.run(&sql, 10);
        assert!(r.error.is_none(), "{:?}", r.error);
        let cat = read_catalog(e.connection(), &Target::Local);
        assert!(cat.warnings.is_empty(), "{:?}", cat.warnings);
        assert_eq!(cat.target, "local");
        assert_eq!(cat.targets, ["local"]);
        assert_eq!(cat.current_database, "memory");
        assert_eq!(cat.current_schema, "main");
        assert!(cat.databases.contains(&"other".to_string()));

        let people = cat.tables.iter().find(|t| t.name == "people").unwrap();
        assert_eq!(people.schema, "s");
        assert_eq!(people.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "name"]);
        assert_eq!(people.columns[1].type_name, "VARCHAR");
        let v = cat.tables.iter().find(|t| t.name == "v").unwrap();
        assert_eq!(v.kind, "view");
        assert_eq!(v.columns[0].name, "one");
        let things = cat.tables.iter().find(|t| t.name == "things").unwrap();
        assert_eq!(things.database, "other");
        assert_eq!(cat.tables.iter().filter(|t| t.name == "people").count(), 1);

        let rr = cat.functions.iter().find(|f| f.name == "regexp_replace").unwrap();
        assert_eq!(rr.params[..3], ["string", "regex", "replacement"]);
        assert!(rr.description.is_some());
        let m = cat.functions.iter().find(|f| f.name == "add_one").unwrap();
        assert_eq!(m.params, ["x"]);
        let pi = cat.functions.iter().find(|f| f.name == "pi").unwrap();
        assert!(pi.params.is_empty(), "{:?}", pi.params);
        assert!(cat.functions.iter().any(|f| f.name == "read_csv" && f.kind == "table"));
        assert!(cat.functions.iter().any(|f| f.name == "json_extract"), "json is built in");
        assert!(!cat.functions.iter().any(|f| f.name == "+"));
        assert!(cat.keywords.iter().any(|k| k == "select"));
        assert!(cat.types.iter().any(|t| t.eq_ignore_ascii_case("varchar")));
        assert!(cat.settings.iter().any(|s| s == "threads"));
    }

    /// Runs a real Quack server in-process. Needs the quack extension already
    /// installed in the extension directory; skipped otherwise.
    #[test]
    fn quack_target_runs_on_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let server = Engine::open_file(&dir.path().join("srv.duckdb")).unwrap();
        if server.connection().execute_batch("LOAD quack").is_err() {
            eprintln!("quack extension not installed; skipping");
            return;
        }
        let setup = "CREATE SCHEMA sales;
             CREATE TABLE sales.orders(order_id BIGINT, amount DECIMAL(18,2));
             INSERT INTO sales.orders VALUES (1, 9.5), (2, 20);
             CREATE TABLE events(id INT, kind VARCHAR);
             INSERT INTO events VALUES (1, 'a'), (2, 'b');
             CREATE VIEW recent AS SELECT id FROM events;
             CREATE MACRO server_macro(a) AS a * 100;
             CALL quack_serve('quack:localhost:9497', token = 'test-token');";
        let r = server.run(setup, 10);
        assert!(r.error.is_none(), "{:?}", r.error);

        let mut client = Engine::open_in_memory().unwrap();
        let r = client.run(
            "LOAD quack; CREATE SECRET (TYPE quack, TOKEN 'test-token');
             ATTACH 'quack:localhost:9497' AS remote;",
            10,
        );
        assert!(r.error.is_none(), "{:?}", r.error);
        let target = Target::quack("remote");
        client.set_target(target.clone());

        let cat = read_catalog(client.connection(), &target);
        assert!(cat.warnings.is_empty(), "{:?}", cat.warnings);
        assert_eq!(cat.targets, ["local", "remote"]);
        assert_eq!(cat.target, "remote");
        assert_eq!(cat.current_database, "srv");
        let orders = cat.tables.iter().find(|t| t.name == "orders").expect("non-main schema table");
        assert_eq!((orders.database.as_str(), orders.schema.as_str()), ("srv", "sales"));
        assert_eq!(orders.columns[1].type_name, "DECIMAL(18,2)");
        assert_eq!(cat.tables.iter().find(|t| t.name == "recent").unwrap().kind, "view");
        assert!(cat.functions.iter().any(|f| f.name == "server_macro"), "server macros are listed");

        // Things that fail through a Quack ATTACH work when run on the server.
        let r = client.run(
            "select e.kind, o.amount from events e join sales.orders o on o.order_id = e.id order by 1",
            10,
        );
        assert!(r.error.is_none(), "{:?}", r.error);
        let rs = r.result.unwrap();
        assert_eq!(rs.columns[1].type_name, "DECIMAL(18,2)");
        assert_eq!(rs.rows, vec![vec![Some("a".into()), Some("9.50".into())], vec![Some("b".into()), Some("20.00".into())]]);

        // Session state carries across statements and runs.
        assert!(client.run("set variable v = 41; create temp table tt as select 1 as x", 10).error.is_none());
        let r = client.run("select getvariable('v') + x, server_macro(1) from tt", 10);
        assert_eq!(r.result.unwrap().rows, vec![vec![Some("42".into()), Some("100".into())]]);

        // Errors come back without the wrapper, pointing into the statement.
        let r = client.run("select 1;\nselect nope\nfrom events", 10);
        let err = r.error.unwrap();
        assert_eq!(err.statement_index, 1);
        assert!(!err.message.contains("quack_query_by_name"), "{}", err.message);
        assert!(err.message.contains("nope"), "{}", err.message);

        // DDL shows up in the next catalog read.
        assert!(client.run("create table later(x int)", 10).error.is_none());
        let cat = read_catalog(client.connection(), &target);
        assert!(cat.tables.iter().any(|t| t.name == "later"));

        // Lint runs on the server too, without executing anything there.
        let mut cache = crate::lint::LintCache::default();
        let sql = "select nope from events;\nselect * from sales.orders o join events e on o.order_id = e.id;\ncreate table lint_only(x int);\nselect x from lint_only";
        let d = crate::lint::lint(client.connection(), &target, sql, &mut cache);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].message.contains("nope") && !d[0].message.contains("quack_query"), "{}", d[0].message);
        assert_eq!(&sql[d[0].start..d[0].end], "nope");
        let r = client.run("select count(*) from duckdb_tables() where table_name = 'lint_only'", 10);
        assert_eq!(r.result.unwrap().rows[0][0].as_deref(), Some("0"));

        client.set_target(Target::Local);
        let cat = read_catalog(client.connection(), &Target::Local);
        assert!(!cat.tables.iter().any(|t| t.database == "remote"), "attached quack catalog is not read locally");
        server.run("FROM quack_stop('quack:localhost:9497')", 10);
    }
}
