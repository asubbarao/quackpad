use std::collections::{BTreeMap, HashSet};

use duckdb::Connection;
use serde::{Deserialize, Serialize};

use crate::source::{remote_databases, string_rows, Remote, RemoteDb, Target};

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
    /// Estimated row count when the engine keeps one.
    pub rows: Option<f64>,
    pub columns: Vec<CatalogColumn>,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct TargetInfo {
    pub name: String,
    /// "local", or the remote kind: "quack", "postgres", "mysql".
    pub kind: String,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct ExtensionInfo {
    pub name: String,
    pub installed: bool,
    pub loaded: bool,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct Catalog {
    /// Where statements run: "local" or the name of an attached remote database.
    pub target: String,
    pub target_kind: String,
    /// Every place statements can be sent to ("local" first).
    pub targets: Vec<TargetInfo>,
    pub current_database: String,
    pub current_schema: String,
    pub databases: Vec<String>,
    pub tables: Vec<CatalogTable>,
    pub functions: Vec<FunctionInfo>,
    pub keywords: Vec<String>,
    pub types: Vec<String>,
    pub settings: Vec<String>,
    /// Every extension the engine knows (all core ones, plus installed
    /// community ones) with its state; a name missing here is community and
    /// not installed. In passthrough this is the remote engine's list.
    pub extensions: Vec<ExtensionInfo>,
    /// Non-fatal problems hit while reading the catalog.
    pub warnings: Vec<String>,
}

// Lists and column sets are flattened with control characters so every
// catalog column is VARCHAR and nothing depends on the json extension.
pub(crate) const ITEM: char = '\u{1f}';
pub(crate) const ROW: char = '\u{1e}';

const FUNCTIONS_SQL: &str = "
    SELECT function_name, function_type,
           array_to_string(list_transform(coalesce(parameters, []), x -> chr(31) || coalesce(x, '')), ''),
           array_to_string(list_transform(coalesce(parameter_types, []), x -> chr(31) || coalesce(x, '')), ''),
           return_type, varargs, description,
           array_to_string(list_transform(coalesce(examples, []), x -> chr(31) || coalesce(x, '')), ''),
           database_name, schema_name
    FROM duckdb_functions()
    WHERE regexp_full_match(function_name, '[A-Za-z_][A-Za-z0-9_]*')
      AND NOT starts_with(function_name, '__')";

const TABLES_SQL: &str = "
    WITH rels AS (
        SELECT database_name, schema_name, table_name AS name, 'table' AS kind, estimated_size AS rows
        FROM duckdb_tables() WHERE NOT internal
        UNION ALL
        SELECT database_name, schema_name, view_name, 'view', NULL FROM duckdb_views() WHERE NOT internal
    )
    SELECT r.database_name, r.schema_name, r.name, r.kind,
           coalesce(string_agg(c.column_name || chr(31) || c.data_type, chr(30) ORDER BY c.column_index), ''),
           r.rows::VARCHAR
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
           coalesce(string_agg(c.column_name || chr(31) || c.data_type, chr(30) ORDER BY c.ordinal_position), ''),
           NULL::VARCHAR
    FROM information_schema.columns c
    JOIN information_schema.tables t USING (table_catalog, table_schema, table_name)
    WHERE c.table_catalog <> 'system'
    GROUP BY ALL";

const PG_TABLES_SQL: &str = "
    SELECT current_database() AS db, n.nspname AS sch, c.relname AS tbl,
           CASE WHEN c.relkind IN ('v', 'm') THEN 'view' ELSE 'table' END AS kind,
           string_agg(a.attname || chr(31) || format_type(a.atttypid, a.atttypmod), chr(30) ORDER BY a.attnum) AS cols,
           CASE WHEN c.reltuples >= 0 THEN c.reltuples::text END AS est
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
    WHERE c.relkind IN ('r', 'v', 'm', 'p', 'f')
      AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast')
      AND n.nspname NOT LIKE 'pg_temp%'
    GROUP BY n.nspname, c.relname, c.relkind, c.reltuples";

const PG_FUNCTIONS_SQL: &str = "
    SELECT p.proname::text AS name,
           CASE p.prokind WHEN 'a' THEN 'aggregate' WHEN 'w' THEN 'window' ELSE 'scalar' END AS kind,
           coalesce(array_to_string(p.proargnames[1:p.pronargs], chr(31)), '') AS arg_names,
           coalesce((SELECT string_agg(format_type(t, NULL), chr(31) ORDER BY o)
                     FROM unnest(p.proargtypes) WITH ORDINALITY u(t, o)), '') AS arg_types,
           format_type(p.prorettype, NULL) AS ret,
           CASE WHEN p.provariadic <> 0 THEN format_type(p.provariadic, NULL) END AS variadic,
           obj_description(p.oid, 'pg_proc') AS descr,
           n.nspname::text AS sch
    FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
    WHERE p.prokind IN ('f', 'a', 'w') AND n.nspname <> 'information_schema' AND p.proname !~ '^_'";

// One row per column: GROUP_CONCAT is capped at 1024 bytes by default.
const MYSQL_COLUMNS_SQL: &str = "
    SELECT c.TABLE_SCHEMA AS sch, c.TABLE_NAME AS tbl,
           CASE WHEN t.TABLE_TYPE = 'VIEW' THEN 'view' ELSE 'table' END AS kind,
           c.COLUMN_NAME AS col, c.COLUMN_TYPE AS typ, CAST(t.TABLE_ROWS AS CHAR) AS est
    FROM information_schema.COLUMNS c
    JOIN information_schema.TABLES t ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME
    WHERE c.TABLE_SCHEMA NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
    ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION";

type Rows = Vec<Vec<Option<String>>>;

fn warn(w: &mut Vec<String>, what: &str, e: String) {
    w.push(format!("{what}: {e}"));
}

fn get(r: &[Option<String>], i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

fn unpack_list(s: &str) -> Vec<String> {
    s.split(ITEM).skip(1).map(str::to_string).collect()
}

fn split_list(s: &str) -> Vec<String> {
    if s.is_empty() {
        vec![]
    } else {
        s.split(ITEM).map(str::to_string).collect()
    }
}

fn unpack_columns(s: &str) -> Vec<CatalogColumn> {
    s.split(ROW)
        .filter(|c| !c.is_empty())
        .map(|c| {
            let (n, t) = c.split_once(ITEM).unwrap_or((c, ""));
            CatalogColumn { name: n.to_string(), type_name: t.to_string() }
        })
        .collect()
}

fn column(conn: &Connection, target: &Target, sql: &str) -> Result<Vec<String>, String> {
    Ok(string_rows(conn, target, sql)?.into_iter().filter_map(|mut r| r.remove(0)).collect())
}

pub fn read_functions(conn: &Connection, target: &Target) -> Result<Vec<FunctionInfo>, String> {
    let rows = string_rows(conn, target, FUNCTIONS_SQL)?;
    Ok(rows
        .into_iter()
        .map(|r| FunctionInfo {
            name: get(&r, 0),
            kind: get(&r, 1),
            params: unpack_list(&get(&r, 2)),
            param_types: unpack_list(&get(&r, 3)),
            return_type: r[4].clone(),
            varargs: r[5].clone(),
            description: r[6].clone(),
            examples: unpack_list(&get(&r, 7)),
            database: r[8].clone(),
            schema: r[9].clone(),
            extension: None,
        })
        .collect())
}

/// Adds (database, schema, table) rows, skipping duplicates and system schemas.
struct TableSink<'a> {
    cat: &'a mut Catalog,
    seen: HashSet<(String, String, String)>,
    hidden: Vec<(String, &'static [&'static str])>,
}

impl TableSink<'_> {
    fn add(&mut self, database: String, schema: String, name: String, kind: String, columns: Vec<CatalogColumn>, rows: Option<f64>) {
        if self.hidden.iter().any(|(db, schemas)| *db == database && schemas.contains(&schema.as_str())) {
            return;
        }
        if !self.seen.insert((database.clone(), schema.clone(), name.clone())) {
            return;
        }
        self.cat.tables.push(CatalogTable { database, schema, name, kind, rows, columns });
    }

    /// Rows shaped (database, schema, name, kind, packed columns, rows).
    fn add_packed(&mut self, rows: Rows, database_override: Option<&str>) {
        for r in rows {
            let db = database_override.map_or_else(|| get(&r, 0), str::to_string);
            let est = r.get(5).cloned().flatten().and_then(|v| v.parse().ok());
            self.add(db, get(&r, 1), get(&r, 2), get(&r, 3), unpack_columns(&get(&r, 4)), est);
        }
    }
}

pub fn read_catalog(conn: &Connection, target: &Target) -> Catalog {
    let remotes = remote_databases(conn);
    let mut cat = Catalog {
        target: target.label(),
        target_kind: kind_name(target.kind()).into(),
        ..Default::default()
    };
    cat.targets.push(TargetInfo { name: "local".into(), kind: "local".into() });
    for r in &remotes {
        cat.targets.push(TargetInfo { name: r.name.clone(), kind: kind_name(Some(r.kind)).into() });
    }
    match target.kind() {
        None | Some(Remote::Quack) => read_duckdb(conn, target, &remotes, &mut cat),
        Some(Remote::Postgres) => read_postgres(conn, target, &mut cat),
        Some(Remote::Mysql) => read_mysql(conn, target, &mut cat),
    }
    cat
}

fn kind_name(kind: Option<Remote>) -> &'static str {
    match kind {
        None => "local",
        Some(Remote::Quack) => "quack",
        Some(Remote::Postgres) => "postgres",
        Some(Remote::Mysql) => "mysql",
    }
}

fn current(conn: &Connection, target: &Target, sql: &str, cat: &mut Catalog) {
    match string_rows(conn, target, sql) {
        Ok(rows) => {
            if let Some(r) = rows.first() {
                cat.current_database = get(r, 0);
                cat.current_schema = get(r, 1);
            }
        }
        Err(e) => warn(&mut cat.warnings, "current database", e),
    }
}

fn read_duckdb(conn: &Connection, target: &Target, remotes: &[RemoteDb], cat: &mut Catalog) {
    current(conn, target, "SELECT current_database(), current_schema()", cat);
    match column(conn, target, "SELECT database_name FROM duckdb_databases() WHERE NOT internal ORDER BY 1") {
        Ok(v) => cat.databases = v,
        Err(e) => warn(&mut cat.warnings, "databases", e),
    }
    match string_rows(
        conn,
        target,
        "SELECT extension_name, installed::VARCHAR, loaded::VARCHAR FROM duckdb_extensions() ORDER BY 1",
    ) {
        Ok(rows) => {
            cat.extensions = rows
                .into_iter()
                .filter_map(|r| {
                    Some(ExtensionInfo {
                        name: r.first()?.clone()?,
                        installed: r.get(1)?.as_deref() == Some("true"),
                        loaded: r.get(2)?.as_deref() == Some("true"),
                    })
                })
                .collect()
        }
        Err(e) => warn(&mut cat.warnings, "extensions", e),
    }

    let local = *target == Target::Local;
    let hidden = if local { remotes.iter().map(|r| (r.name.clone(), r.kind.system_schemas())).collect() } else { vec![] };
    let mut results = Vec::new();
    for (what, sql) in [("tables", TABLES_SQL), ("information_schema", INFO_SCHEMA_SQL)] {
        results.push((what, string_rows(conn, target, sql)));
    }
    // Catalog mode: a Quack catalog does not list its tables locally, so ask
    // the server and show its default database under the attached name.
    let mut attached = Vec::new();
    if local {
        for r in remotes.iter().filter(|r| r.kind == Remote::Quack) {
            let server = Target::quack(&r.name);
            let rows = column(conn, &server, "SELECT current_database()").and_then(|dbs| {
                let home = dbs.into_iter().next().unwrap_or_default();
                string_rows(conn, &server, TABLES_SQL)
                    .map(|rows| rows.into_iter().filter(|row| get(row, 0) == home).collect::<Rows>())
            });
            attached.push((r.name.clone(), rows));
        }
    }

    let mut sink = TableSink { cat, seen: HashSet::new(), hidden };
    for (what, rows) in results {
        match rows {
            Ok(rows) => sink.add_packed(rows, None),
            Err(e) => warn(&mut sink.cat.warnings, what, e),
        }
    }
    for (name, rows) in attached {
        match rows {
            Ok(rows) => sink.add_packed(rows, Some(&name)),
            Err(e) => warn(&mut sink.cat.warnings, &format!("tables on {name}"), e),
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
    read_lists(conn, target, &lists, cat);
}

fn read_lists(conn: &Connection, target: &Target, lists: &[(&str, &str)], cat: &mut Catalog) {
    for (what, sql) in lists {
        match column(conn, target, sql) {
            Ok(v) => match *what {
                "keywords" => cat.keywords = v,
                "types" => cat.types = v,
                _ => cat.settings = v,
            },
            Err(e) => warn(&mut cat.warnings, what, e),
        }
    }
}

/// Keywords for engines that cannot list their own: DuckDB's are close enough
/// for completion.
fn local_keywords(conn: &Connection) -> Vec<String> {
    column(conn, &Target::Local, "SELECT DISTINCT keyword_name FROM duckdb_keywords() ORDER BY 1").unwrap_or_default()
}

fn read_postgres(conn: &Connection, target: &Target, cat: &mut Catalog) {
    current(conn, target, "SELECT current_database(), current_schema()", cat);
    cat.databases = vec![cat.current_database.clone()];
    let tables = string_rows(conn, target, PG_TABLES_SQL);
    let mut sink = TableSink { cat, seen: HashSet::new(), hidden: vec![] };
    match tables {
        Ok(rows) => sink.add_packed(rows, None),
        Err(e) => warn(&mut sink.cat.warnings, "tables", e),
    }
    let database = cat.current_database.clone();
    match string_rows(conn, target, PG_FUNCTIONS_SQL) {
        Ok(rows) => {
            cat.functions = rows
                .into_iter()
                .map(|r| {
                    let types = split_list(&get(&r, 3));
                    let mut names = split_list(&get(&r, 2));
                    if names.len() != types.len() {
                        names.clear();
                    }
                    FunctionInfo {
                        name: get(&r, 0),
                        kind: get(&r, 1),
                        params: names,
                        param_types: types,
                        return_type: r[4].clone(),
                        varargs: r[5].clone(),
                        description: r[6].clone(),
                        examples: vec![],
                        database: Some(database.clone()),
                        schema: r[7].clone(),
                        extension: None,
                    }
                })
                .collect()
        }
        Err(e) => warn(&mut cat.warnings, "functions", e),
    }
    let lists = [
        ("keywords", "SELECT word FROM pg_get_keywords() ORDER BY 1"),
        (
            "types",
            "SELECT DISTINCT format_type(oid, NULL) FROM pg_type
             WHERE typtype IN ('b', 'd', 'e', 'r', 'm') AND typname !~ '^_' ORDER BY 1",
        ),
        ("settings", "SELECT name FROM pg_settings ORDER BY 1"),
    ];
    read_lists(conn, target, &lists, cat);
}

fn read_mysql(conn: &Connection, target: &Target, cat: &mut Catalog) {
    current(conn, target, "SELECT DATABASE() AS db, DATABASE() AS sch", cat);
    cat.databases = vec![cat.current_database.clone()];
    match string_rows(conn, target, MYSQL_COLUMNS_SQL) {
        Ok(rows) => {
            let mut grouped: BTreeMap<(String, String), (String, Option<f64>, Vec<CatalogColumn>)> = BTreeMap::new();
            for r in rows {
                let entry = grouped
                    .entry((get(&r, 0), get(&r, 1)))
                    .or_insert_with(|| (get(&r, 2), r[5].clone().and_then(|v| v.parse().ok()), vec![]));
                entry.2.push(CatalogColumn { name: get(&r, 3), type_name: get(&r, 4) });
            }
            let mut sink = TableSink { cat, seen: HashSet::new(), hidden: vec![] };
            for ((schema, name), (kind, rows, columns)) in grouped {
                // MySQL has no separate database level: the schema is the database.
                sink.add(schema.clone(), schema, name, kind, columns, rows);
            }
        }
        Err(e) => warn(&mut cat.warnings, "tables", e),
    }
    match string_rows(
        conn,
        target,
        "SELECT ROUTINE_NAME AS name, ROUTINE_SCHEMA AS sch, CAST(DATA_TYPE AS CHAR) AS ret, CAST(ROUTINE_COMMENT AS CHAR) AS descr
         FROM information_schema.ROUTINES WHERE ROUTINE_TYPE = 'FUNCTION'",
    ) {
        Ok(rows) => {
            cat.functions = rows
                .into_iter()
                .map(|r| FunctionInfo {
                    name: get(&r, 0),
                    kind: "scalar".into(),
                    params: vec![],
                    param_types: vec![],
                    return_type: r[2].clone(),
                    varargs: None,
                    description: r[3].clone().filter(|d| !d.is_empty()),
                    examples: vec![],
                    database: r[1].clone(),
                    schema: r[1].clone(),
                    extension: None,
                })
                .collect()
        }
        Err(e) => warn(&mut cat.warnings, "functions", e),
    }
    cat.keywords = column(conn, target, "SELECT LOWER(WORD) AS word FROM information_schema.KEYWORDS ORDER BY 1")
        .map(|words| words.into_iter().filter(|w| w.chars().all(|c| c.is_ascii_alphabetic() || c == '_')).collect())
        .unwrap_or_else(|_| local_keywords(conn));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;

    fn names(cat: &Catalog) -> Vec<String> {
        cat.targets
            .iter()
            .map(|t| if t.kind == "local" { t.name.clone() } else { format!("{}:{}", t.name, t.kind) })
            .collect()
    }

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
        assert_eq!(names(&cat), ["local"]);
        assert_eq!(cat.current_database, "memory");
        assert_eq!(cat.current_schema, "main");
        assert!(cat.databases.contains(&"other".to_string()));
        let json = cat.extensions.iter().find(|e| e.name == "json").expect("json extension listed");
        assert!(json.loaded, "json is statically linked, so loaded");
        // Whether a given core extension is installed depends on the machine;
        // that some are listed without being loaded does not.
        assert!(cat.extensions.iter().any(|e| !e.loaded), "extensions that are not loaded are listed too");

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
        assert_eq!(names(&cat), ["local", "remote:quack"]);
        assert_eq!((cat.target.as_str(), cat.target_kind.as_str()), ("remote", "quack"));
        assert_eq!(cat.current_database, "srv");
        let orders = cat.tables.iter().find(|t| t.name == "orders").expect("non-main schema table");
        assert_eq!((orders.database.as_str(), orders.schema.as_str()), ("srv", "sales"));
        assert_eq!(orders.columns[1].type_name, "DECIMAL(18,2)");
        assert_eq!(orders.rows, Some(2.0));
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

        // Stats come from the server in passthrough mode.
        let st = crate::stats::table_stats(client.connection(), &target, "srv", "main", "events", &["id".into(), "kind".into()])
            .unwrap();
        assert_eq!(st.rows, Some(2.0));
        assert_eq!(st.columns.iter().find(|c| c.name == "kind").unwrap().distinct, Some(2.0));

        // Catalog mode: statements run locally, and the server's tables are
        // listed under the attached name.
        client.set_target(Target::Local);
        let cat = read_catalog(client.connection(), &Target::Local);
        assert!(cat.warnings.is_empty(), "{:?}", cat.warnings);
        assert_eq!(cat.target_kind, "local");
        let ev = cat.tables.iter().find(|t| t.database == "remote" && t.name == "events").expect("attach-mode table");
        assert_eq!(ev.schema, "main");
        assert_eq!(ev.columns.len(), 2);
        let r = client.run("select count(*) from remote.events", 10);
        assert_eq!(r.result.unwrap().rows[0][0].as_deref(), Some("2"));
        let st = crate::stats::table_stats(client.connection(), &Target::Local, "remote", "main", "events", &["id".into()]).unwrap();
        assert_eq!(st.rows, Some(2.0), "attach-mode stats are read on the server");
        server.run("FROM quack_stop('quack:localhost:9497')", 10);
    }

    /// Needs QUACKPAD_PG (a libpq connection string) and the postgres
    /// extension installed; skipped otherwise.
    #[test]
    fn postgres_attach_and_passthrough() {
        let Ok(dsn) = std::env::var("QUACKPAD_PG") else {
            eprintln!("QUACKPAD_PG not set; skipping");
            return;
        };
        let mut e = Engine::open_in_memory().unwrap();
        let setup = "drop schema if exists qp cascade; create schema qp;
            create table qp.customers(id int primary key, name text);
            create table qp.orders(order_id int, customer_id int, amount numeric(10,2));
            insert into qp.customers select g, 'c' || (g % 20) from generate_series(1, 300) g;
            insert into qp.orders select g, g % 300 + 1, g from generate_series(1, 900) g;
            analyze qp.customers; analyze qp.orders;
            create or replace function qp.add_tax(amount numeric, rate numeric) returns numeric
              language sql as 'select amount * (1 + rate)'";
        let r = e.run(
            &format!(
                "LOAD postgres_scanner; ATTACH '{dsn}' AS pg (TYPE postgres); CALL postgres_execute('pg', {})",
                crate::source::sql_string(setup)
            ),
            10,
        );
        assert!(r.error.is_none(), "{:?}", r.error);

        // Catalog mode lists Postgres tables without its system schemas.
        let cat = read_catalog(e.connection(), &Target::Local);
        assert!(names(&cat).contains(&"pg:postgres".to_string()), "{:?}", names(&cat));
        assert!(cat.tables.iter().any(|t| t.database == "pg" && t.schema == "qp" && t.name == "orders"));
        assert!(!cat.tables.iter().any(|t| t.database == "pg" && t.schema == "pg_catalog"));

        let target = crate::source::resolve_target(e.connection(), "pg").unwrap();
        e.set_target(target.clone());
        let cat = read_catalog(e.connection(), &target);
        assert!(cat.warnings.is_empty(), "{:?}", cat.warnings);
        assert_eq!(cat.target_kind, "postgres");
        assert_eq!(cat.current_schema, "public");
        let orders = cat.tables.iter().find(|t| t.schema == "qp" && t.name == "orders").unwrap();
        assert_eq!(orders.columns[2].type_name, "numeric(10,2)");
        assert_eq!(orders.rows, Some(900.0));
        let tax = cat.functions.iter().find(|f| f.name == "add_tax").unwrap();
        assert_eq!(tax.params, ["amount", "rate"]);
        assert_eq!(tax.param_types, ["numeric", "numeric"]);
        assert!(cat.functions.iter().any(|f| f.name == "left" && f.schema.as_deref() == Some("pg_catalog")));
        assert!(cat.keywords.iter().any(|k| k == "select"));

        // Postgres SQL runs as-is, including Postgres-only syntax and DDL.
        let r = e.run(
            "create temp table seen as select 1 as x;
             select c.name, sum(o.amount)::float8 as total from qp.orders o join qp.customers c on c.id = o.customer_id
             where c.name ~ '^c1' group by 1 order by 1 limit 2",
            10,
        );
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(r.result.unwrap().rows[0][0].as_deref(), Some("c1"));

        // Errors and lint come from Postgres itself.
        let r = e.run("select nope from qp.customers", 10);
        let msg = r.error.unwrap().message;
        assert!(msg.starts_with("ERROR: column \"nope\" does not exist"), "{msg}");
        let mut cache = crate::lint::LintCache::default();
        let sql = "select nope\nfrom qp.customers;\ninsert into qp.orders values (1, 1, 1);\nselect id from qp.customers where name ~ 'x'";
        let d = crate::lint::lint(e.connection(), &target, sql, &mut cache);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(&sql[d[0].start..d[0].end], "nope");
        assert!(!d[0].message.contains("LINE"), "{}", d[0].message);
        let r = e.run("select count(*)::int from qp.orders", 10);
        assert_eq!(r.result.unwrap().rows[0][0].as_deref(), Some("900"), "lint must not insert");

        let st = crate::stats::table_stats(e.connection(), &target, "", "qp", "customers", &[]).unwrap();
        assert_eq!(st.rows, Some(300.0));
        let name = st.columns.iter().find(|c| c.name == "name").unwrap();
        assert_eq!(name.distinct, Some(20.0));
        let id = st.columns.iter().find(|c| c.name == "id").unwrap();
        assert_eq!(id.distinct, Some(300.0), "negative n_distinct is scaled by rows");

        e.set_target(Target::Local);
        let st = crate::stats::table_stats(e.connection(), &Target::Local, "pg", "qp", "customers", &[]).unwrap();
        assert_eq!(st.rows, Some(300.0), "attach-mode stats go to Postgres");
    }

    /// Needs QUACKPAD_MYSQL (a mysql_scanner connection string) and the mysql
    /// extension installed; skipped otherwise.
    #[test]
    fn mysql_attach_and_passthrough() {
        let Ok(dsn) = std::env::var("QUACKPAD_MYSQL") else {
            eprintln!("QUACKPAD_MYSQL not set; skipping");
            return;
        };
        let mut e = Engine::open_in_memory().unwrap();
        let r = e.run(
            &format!(
                "LOAD mysql_scanner; ATTACH '{dsn}' AS my (TYPE mysql);
                 CALL mysql_execute('my', 'drop table if exists orders');
                 CALL mysql_execute('my', 'drop table if exists customers');
                 CALL mysql_execute('my', 'create table customers(id int primary key, name varchar(20), key(name))');
                 CALL mysql_execute('my', 'create table orders(order_id int, customer_id int, amount decimal(10,2))');
                 CALL mysql_execute('my', 'insert into customers select seq, concat(''c'', seq % 20) from seq_1_to_300');
                 CALL mysql_execute('my', 'analyze table customers')"
            ),
            10,
        );
        assert!(r.error.is_none(), "{:?}", r.error);

        let cat = read_catalog(e.connection(), &Target::Local);
        assert!(names(&cat).contains(&"my:mysql".to_string()), "{:?}", names(&cat));
        assert!(cat.tables.iter().any(|t| t.database == "my" && t.name == "orders"));
        assert!(!cat.tables.iter().any(|t| t.database == "my" && t.schema == "information_schema"));

        let target = crate::source::resolve_target(e.connection(), "my").unwrap();
        e.set_target(target.clone());
        let cat = read_catalog(e.connection(), &target);
        assert!(cat.warnings.is_empty(), "{:?}", cat.warnings);
        assert_eq!((cat.target_kind.as_str(), cat.current_database.as_str()), ("mysql", "quackpad_test"));
        let orders = cat.tables.iter().find(|t| t.name == "orders").unwrap();
        assert_eq!(orders.schema, "quackpad_test");
        assert_eq!(orders.columns[2].type_name, "decimal(10,2)");
        assert!(cat.keywords.iter().any(|k| k == "select"));
        assert!(!cat.keywords.iter().any(|k| k == "&&"));

        let r = e.run("insert into orders values (1, 1, 9.5); select c.name, o.amount from orders o join customers c on c.id = o.customer_id", 10);
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(r.result.unwrap().rows, vec![vec![Some("c1".into()), Some("9.50".into())]]);

        let r = e.run("select nope from customers", 10);
        assert_eq!(r.error.unwrap().message, "Unknown column 'nope' in 'SELECT'");

        let mut cache = crate::lint::LintCache::default();
        let sql = "select id,\n  nope from customers;\ndelete from orders;\nselec 1";
        let d = crate::lint::lint(e.connection(), &target, sql, &mut cache);
        let found: Vec<&str> = d.iter().map(|d| &sql[d.start..d.end]).collect();
        assert_eq!(found, ["nope"], "{d:?}");
        let r = e.run("select count(*) from orders", 10);
        assert_eq!(r.result.unwrap().rows[0][0].as_deref(), Some("1"), "lint must not delete");

        let st = crate::stats::table_stats(e.connection(), &target, "quackpad_test", "quackpad_test", "customers", &[]).unwrap();
        assert!(st.rows.is_some());
        assert!(st.columns.iter().any(|c| c.name == "name" && c.distinct.is_some()), "{:?}", st.columns);
    }
}
