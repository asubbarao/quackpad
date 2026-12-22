use std::sync::Arc;
use std::time::Instant;

use duckdb::arrow::array::{Array, RecordBatch};
use duckdb::arrow::datatypes::DataType;
use duckdb::arrow::util::display::{ArrayFormatter, FormatOptions};
use duckdb::core::LogicalTypeId;
use duckdb::{Connection, InterruptHandle};
use serde::Serialize;

use crate::source::{clean_error, wrap, Target};
use crate::split::{split_statements, utf16_offset};

/// Cells longer than this are cut so one huge JSON/BLOB value can't stall the UI.
const MAX_CELL_CHARS: usize = 20_000;
const MAX_NESTED_CELL_CHARS: usize = 250_000;

#[derive(Debug, Serialize, Clone)]
pub struct ColumnInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub type_name: String,
    pub numeric: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct ResultSet {
    pub columns: Vec<ColumnInfo>,
    pub rows: Vec<Vec<Option<String>>>,
    /// Rows returned; when `truncated` is set this is only a lower bound.
    pub row_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct RunError {
    pub message: String,
    pub statement_index: usize,
    /// UTF-16 offsets of the failing statement within the submitted text.
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Serialize, Clone)]
pub struct RunResponse {
    /// Where the statements ran ("local" or a Quack database name).
    pub target: String,
    pub statement_count: usize,
    pub executed: usize,
    pub result: Option<ResultSet>,
    pub error: Option<RunError>,
    pub interrupted: bool,
    pub elapsed_ms: f64,
}

pub struct Engine {
    conn: Connection,
    target: Target,
}

impl Engine {
    pub fn from_connection(conn: Connection) -> Self {
        Self { conn, target: Target::Local }
    }
    pub fn open_in_memory() -> duckdb::Result<Self> {
        Ok(Self { conn: Connection::open_in_memory()?, target: Target::Local })
    }

    pub fn open_file(path: &std::path::Path) -> duckdb::Result<Self> {
        Ok(Self { conn: Connection::open(path)?, target: Target::Local })
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn set_target(&mut self, target: Target) {
        self.target = target;
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn interrupt_handle(&self) -> Arc<InterruptHandle> {
        self.conn.interrupt_handle()
    }

    /// Runs every statement in `sql` in order and returns the last statement's
    /// rows. Execution stops at the first failing statement.
    pub fn run(&self, sql: &str, row_limit: usize) -> RunResponse {
        let started = Instant::now();
        let spans = split_statements(sql);
        let mut resp = RunResponse {
            target: self.target.label(),
            statement_count: spans.len(),
            executed: 0,
            result: None,
            error: None,
            interrupted: false,
            elapsed_ms: 0.0,
        };
        for (idx, span) in spans.iter().enumerate() {
            let text = wrap(&self.target, &sql[span.start..span.end]);
            let is_last = idx + 1 == spans.len();
            let outcome = if is_last {
                self.query(&text, row_limit).map(Some)
            } else {
                self.execute(&text).map(|_| None)
            }
            .map_err(|m| clean_error(&self.target, m));
            match outcome {
                Ok(rs) => {
                    resp.executed += 1;
                    resp.result = rs;
                }
                Err(message) => {
                    resp.interrupted = message.contains("INTERRUPT") || message.contains("Interrupted");
                    resp.error = Some(RunError {
                        message,
                        statement_index: idx,
                        start: utf16_offset(sql, span.start),
                        end: utf16_offset(sql, span.end),
                    });
                    break;
                }
            }
        }
        resp.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        resp
    }

    fn execute(&self, text: &str) -> Result<(), String> {
        let mut stmt = self.conn.prepare(text).map_err(err_text)?;
        stmt.execute([]).map_err(err_text)?;
        Ok(())
    }

    fn query(&self, text: &str, row_limit: usize) -> Result<ResultSet, String> {
        let mut stmt = self.conn.prepare(text).map_err(err_text)?;
        // Streaming keeps a huge result from being materialised when only the
        // first `row_limit` rows are shown.
        drop(stmt.stream_arrow([]).map_err(err_text)?);
        let schema = stmt.schema();
        let logical: Vec<LogicalTypeId> = (0..schema.fields().len()).map(|i| stmt.column_logical_type(i).id()).collect();
        let columns: Vec<ColumnInfo> = schema
            .fields()
            .iter()
            .zip(&logical)
            .map(|(f, id)| ColumnInfo {
                name: f.name().clone(),
                type_name: duckdb_label(*id).map_or_else(|| type_label(f.data_type()), str::to_string),
                numeric: is_numeric(f.data_type()),
            })
            .collect();

        let opts = FormatOptions::default()
            .with_null("")
            .with_timestamp_format(Some("%Y-%m-%d %H:%M:%S%.f"))
            .with_timestamp_tz_format(Some("%Y-%m-%d %H:%M:%S%.f%:z"))
            .with_display_error(true);
        let mut rows = Vec::new();
        let mut truncated = false;
        loop {
            let chunk = match stmt.step().map_err(err_text)? {
                Some(chunk) => RecordBatch::from(&chunk),
                None => break,
            };
            if rows.len() >= row_limit {
                truncated = true;
                break;
            }
            append_rows(&chunk, &logical, &opts, row_limit, &mut rows)?;
        }
        if rows.len() > row_limit {
            rows.truncate(row_limit);
            truncated = true;
        }
        Ok(ResultSet { columns, row_count: rows.len(), rows, truncated })
    }
}

fn append_rows(
    batch: &RecordBatch,
    logical: &[LogicalTypeId],
    opts: &FormatOptions,
    row_limit: usize,
    rows: &mut Vec<Vec<Option<String>>>,
) -> Result<(), String> {
    let formatters = batch
        .columns()
        .iter()
        .map(|a| ArrayFormatter::try_new(a.as_ref(), opts).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    // Arrow's display formatter renders STRUCT/LIST as a lossy, non-JSON
    // preview (`[{id: foo, ...}]`). Keep these values structured for the
    // grid's inspector, including null fields and arbitrarily nested lists.
    let nested: Vec<_> = batch.columns().iter().map(nested_values).collect();
    // One row past the limit is kept so the caller can tell the result was cut.
    let take = batch.num_rows().min((row_limit + 1).saturating_sub(rows.len()));
    for r in 0..take {
        let row = batch
            .columns()
            .iter()
            .zip(&formatters)
            .zip(logical)
            .zip(&nested)
            .map(|(((col, f), id), structured)| {
                if col.is_null(r) {
                    None
                } else {
                    let mut s = structured.as_ref().and_then(|values| values.get(r)).and_then(Clone::clone)
                        .unwrap_or_else(|| match (id, binary_value(col.as_ref(), r)) {
                            (LogicalTypeId::Blob, Some(bytes)) => blob_text(bytes),
                            (LogicalTypeId::Bit, Some(bytes)) => bit_text(bytes),
                            _ => f.value(r).to_string(),
                        });
                    let limit = if structured.is_some() { MAX_NESTED_CELL_CHARS } else { MAX_CELL_CHARS };
                    if s.len() > limit {
                        if structured.is_some() {
                            // A partial JSON object would look complete in the
                            // inspector but fail to parse. Be explicit instead.
                            s = format!("Nested value exceeds {limit} bytes; narrow it with UNNEST");
                        } else {
                            let cut = s.char_indices().nth(MAX_CELL_CHARS).map_or(s.len(), |(i, _)| i);
                            s.truncate(cut);
                            s.push('…');
                        }
                    }
                    Some(s)
                }
            })
            .collect();
        rows.push(row);
    }
    Ok(())
}

fn nested_values(col: &std::sync::Arc<dyn Array>) -> Option<Vec<Option<String>>> {
    use arrow::datatypes::{Field, Schema};
    use arrow::json::writer::{JsonArray, WriterBuilder};
    use serde_json::{Map, Value};
    if !matches!(col.data_type(), DataType::Struct(_) | DataType::List(_) | DataType::LargeList(_)
        | DataType::FixedSizeList(_, _) | DataType::ListView(_) | DataType::LargeListView(_) | DataType::Map(_, _)) {
        return None;
    }
    let schema = Arc::new(Schema::new(vec![Field::new("value", col.data_type().clone(), true)]));
    let one_column = RecordBatch::try_new(schema, vec![col.clone()]).ok()?;
    let mut writer = WriterBuilder::new().with_explicit_nulls(true).build::<_, JsonArray>(Vec::new());
    writer.write(&one_column).ok()?;
    writer.finish().ok()?;
    let rows: Vec<Map<String, Value>> = serde_json::from_slice(&writer.into_inner()).ok()?;
    Some(rows.into_iter().map(|row| row.get("value").map(Value::to_string)).collect())
}

fn binary_value(col: &dyn Array, r: usize) -> Option<&[u8]> {
    use duckdb::arrow::array::{AsArray, BinaryArray, LargeBinaryArray};
    if let Some(a) = col.as_any().downcast_ref::<BinaryArray>() {
        return Some(a.value(r));
    }
    if let Some(a) = col.as_any().downcast_ref::<LargeBinaryArray>() {
        return Some(a.value(r));
    }
    col.as_binary_view_opt().map(|a| a.value(r))
}

/// DuckDB's BLOB rendering: printable ASCII as-is, everything else as \xNN.
fn blob_text(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        if (0x20..0x7f).contains(&b) && b != b'\\' && b != b'\'' && b != b'"' {
            s.push(b as char);
        } else {
            s.push_str(&format!("\\x{b:02X}"));
        }
    }
    s
}

/// DuckDB stores BIT as a padding-count byte followed by the bits, left-padded.
fn bit_text(bytes: &[u8]) -> String {
    let Some((&pad, data)) = bytes.split_first() else { return String::new() };
    data.iter()
        .flat_map(|b| (0..8).rev().map(move |i| if b >> i & 1 == 1 { '1' } else { '0' }))
        .skip(pad as usize)
        .collect()
}

/// Names for types whose Arrow export loses the DuckDB type.
fn duckdb_label(id: LogicalTypeId) -> Option<&'static str> {
    Some(match id {
        LogicalTypeId::Hugeint => "HUGEINT",
        LogicalTypeId::UHugeint => "UHUGEINT",
        LogicalTypeId::Uuid => "UUID",
        LogicalTypeId::Bit => "BIT",
        LogicalTypeId::Enum => "ENUM",
        LogicalTypeId::TimeTZ => "TIMETZ",
        LogicalTypeId::TimestampS => "TIMESTAMP_S",
        LogicalTypeId::TimestampMs => "TIMESTAMP_MS",
        LogicalTypeId::TimestampNs => "TIMESTAMP_NS",
        LogicalTypeId::Union => "UNION",
        LogicalTypeId::Map => "MAP",
        _ => return None,
    })
}

pub(crate) fn err_text(e: duckdb::Error) -> String {
    e.to_string()
}

fn is_numeric(dt: &DataType) -> bool {
    use DataType::*;
    matches!(
        dt,
        Int8 | Int16 | Int32 | Int64 | UInt8 | UInt16 | UInt32 | UInt64 | Float16 | Float32 | Float64
            | Decimal32(..) | Decimal64(..) | Decimal128(..) | Decimal256(..)
    )
}

/// DuckDB-style names for the Arrow types DuckDB exports.
fn type_label(dt: &DataType) -> String {
    use DataType::*;
    match dt {
        Boolean => "BOOLEAN".into(),
        Int8 => "TINYINT".into(),
        Int16 => "SMALLINT".into(),
        Int32 => "INTEGER".into(),
        Int64 => "BIGINT".into(),
        UInt8 => "UTINYINT".into(),
        UInt16 => "USMALLINT".into(),
        UInt32 => "UINTEGER".into(),
        UInt64 => "UBIGINT".into(),
        Float16 | Float32 => "FLOAT".into(),
        Float64 => "DOUBLE".into(),
        Decimal32(p, s) | Decimal64(p, s) => format!("DECIMAL({p},{s})"),
        Decimal128(p, s) | Decimal256(p, s) => format!("DECIMAL({p},{s})"),
        Utf8 | LargeUtf8 | Utf8View => "VARCHAR".into(),
        Binary | LargeBinary | BinaryView | FixedSizeBinary(_) => "BLOB".into(),
        Date32 | Date64 => "DATE".into(),
        Time32(_) | Time64(_) => "TIME".into(),
        Timestamp(_, Some(_)) => "TIMESTAMPTZ".into(),
        Timestamp(_, None) => "TIMESTAMP".into(),
        Interval(_) | Duration(_) => "INTERVAL".into(),
        List(f) | LargeList(f) | ListView(f) | LargeListView(f) => format!("{}[]", type_label(f.data_type())),
        FixedSizeList(f, n) => format!("{}[{n}]", type_label(f.data_type())),
        Struct(_) => "STRUCT".into(),
        Map(..) => "MAP".into(),
        Dictionary(_, v) => match v.as_ref() {
            Utf8 | LargeUtf8 => "ENUM".into(),
            other => type_label(other),
        },
        Union(..) => "UNION".into(),
        Null => "NULL".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_all_and_returns_last() {
        let e = Engine::open_in_memory().unwrap();
        let r = e.run("create table t(a int, b varchar); insert into t values (1,'x'),(2,null); select * from t order by a", 100);
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(r.statement_count, 3);
        assert_eq!(r.executed, 3);
        let rs = r.result.unwrap();
        assert_eq!(rs.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(rs.columns[0].type_name, "INTEGER");
        assert!(rs.columns[0].numeric);
        assert_eq!(rs.rows, vec![vec![Some("1".into()), Some("x".into())], vec![Some("2".into()), None]]);
    }

    #[test]
    fn nested_results_keep_full_json_and_null_fields() {
        let e = Engine::open_in_memory().unwrap();
        let sql = "SELECT [{'id':'basic_info', 'name':NULL, 'sections':[{'id':'about'}]}] AS categories";
        let result = e.run(sql, 10);
        assert!(result.error.is_none(), "{:?}", result.error);
        let value = result.result.unwrap().rows[0][0].clone().unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&value).unwrap();
        assert_eq!(parsed[0]["id"], "basic_info");
        assert!(parsed[0]["name"].is_null());
        assert_eq!(parsed[0]["sections"][0]["id"], "about");
    }

    #[test]
    fn select_in_the_middle_is_fine() {
        let e = Engine::open_in_memory().unwrap();
        let r = e.run("select 1; select 42 as answer", 10);
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(r.result.unwrap().rows, vec![vec![Some("42".into())]]);
    }

    #[test]
    fn stops_at_error_and_points_at_statement() {
        let e = Engine::open_in_memory().unwrap();
        let sql = "select 1;\nselect * from nope;\ncreate table never(x int)";
        let r = e.run(sql, 10);
        let err = r.error.unwrap();
        assert_eq!(err.statement_index, 1);
        assert_eq!(&sql[err.start..err.end], "select * from nope");
        assert!(err.message.contains("nope"));
        assert_eq!(r.executed, 1);
        let r2 = e.run("select count(*) from duckdb_tables() where table_name = 'never'", 10);
        assert_eq!(r2.result.unwrap().rows[0][0].as_deref(), Some("0"));
    }

    #[test]
    fn truncates_large_results() {
        let e = Engine::open_in_memory().unwrap();
        let r = e.run("select * from range(1000000)", 500);
        let rs = r.result.unwrap();
        assert_eq!(rs.rows.len(), 500);
        assert!(rs.truncated);
        let r = e.run("select * from range(500)", 500);
        let rs = r.result.unwrap();
        assert_eq!(rs.rows.len(), 500);
        assert!(!rs.truncated);
    }

    #[test]
    fn session_state_persists_between_runs() {
        let e = Engine::open_in_memory().unwrap();
        assert!(e.run("create temp table tt as select 7 as v; set variable x = 5", 10).error.is_none());
        let r = e.run("select v + getvariable('x') from tt", 10);
        assert_eq!(r.result.unwrap().rows[0][0].as_deref(), Some("12"));
    }

    #[test]
    fn ddl_last_and_types_format() {
        let e = Engine::open_in_memory().unwrap();
        let r = e.run("create table z(x int)", 10);
        assert!(r.error.is_none());
        let r = e.run(
            "select timestamp '2024-01-02 03:04:05' ts, date '2024-01-02' d, [1,2] l, {'a': 1} s, 1.5::decimal(4,2) dc, 'x'::blob bl",
            10,
        );
        assert!(r.error.is_none(), "{:?}", r.error);
        let rs = r.result.unwrap();
        println!("{:?}\n{:?}", rs.columns, rs.rows);
        assert_eq!(rs.rows[0][0].as_deref(), Some("2024-01-02 03:04:05"));
        assert_eq!(rs.rows[0][1].as_deref(), Some("2024-01-02"));
        assert_eq!(rs.columns[2].type_name, "INTEGER[]");
    }

    #[test]
    fn interrupt_stops_query() {
        let e = Engine::open_in_memory().unwrap();
        let h = e.interrupt_handle();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            h.interrupt();
        });
        let r = e.run("select count(*) from range(10000000000) a", 10);
        t.join().unwrap();
        let err = r.error.expect("should be interrupted");
        assert!(r.interrupted, "{}", err.message);
    }

    #[test]
    fn named_timezone_results_render() {
        use duckdb::arrow::array::TimestampMicrosecondArray;
        use duckdb::arrow::datatypes::{Field, Schema};
        let values = Arc::new(TimestampMicrosecondArray::from(vec![Some(0), None]).with_timezone("UTC"));
        let schema = Arc::new(Schema::new(vec![Field::new("ts", values.data_type().clone(), true)]));
        let batch = RecordBatch::try_new(schema, vec![values]).unwrap();
        let opts = FormatOptions::default().with_timestamp_tz_format(Some("%Y-%m-%d %H:%M:%S%:z"));
        let mut rows = Vec::new();
        append_rows(&batch, &[LogicalTypeId::Timestamp], &opts, 10, &mut rows).unwrap();
        assert_eq!(rows, vec![vec![Some("1970-01-01 00:00:00+00:00".into())], vec![None]]);
    }
}

/// Shareable wrapper so callers outside this crate can hold the handle
/// without depending on duckdb directly.
pub struct InterruptHandleRef(pub Arc<InterruptHandle>);

impl InterruptHandleRef {
    pub fn interrupt(&self) {
        self.0.interrupt();
    }
}

#[cfg(test)]
mod type_rendering {
    use super::*;

    #[test]
    fn many_types_render() {
        let e = Engine::open_in_memory().unwrap();
        e.connection().execute_batch("SET autoinstall_known_extensions = false").unwrap();
        let r = e.run(
            "select 1::hugeint h, uuid '00000000-0000-0000-0000-000000000001' u, interval 3 day i,
                    'a'::enum_t_missing e from range(1)", 5);
        assert!(r.error.is_some()); // unknown type is a clean error, not a panic
        let r = e.run(
            "create type mood as enum ('happy', 'sad');
             select 1::hugeint h, uuid '00000000-0000-0000-0000-000000000001' u, interval 3 day i,
                    'happy'::mood m, map {'k': 1} mp, 12.5::double d, time '01:02:03' t,
                    timestamp '2024-01-02 03:04:05.123' tsf, 1::utinyint ut, [[1],[2]] nested,
                    union_value(num := 2) un, '101'::bit b, 1e40::double big",
            5,
        );
        assert!(r.error.is_none(), "{:?}", r.error);
        let rs = r.result.unwrap();
        for (c, v) in rs.columns.iter().zip(&rs.rows[0]) {
            println!("{} {} = {:?}", c.name, c.type_name, v);
        }
        let get = |name: &str| {
            let i = rs.columns.iter().position(|c| c.name == name).unwrap();
            (rs.columns[i].type_name.clone(), rs.rows[0][i].clone().unwrap())
        };
        assert_eq!(get("tsf").1, "2024-01-02 03:04:05.123");
        assert_eq!(get("h"), ("HUGEINT".into(), "1".into()));
        assert_eq!(get("u").0, "UUID");
        assert_eq!(get("b"), ("BIT".into(), "101".into()));
        assert!(get("h").0 == "HUGEINT" && rs.columns[0].numeric);
        let r = e.run("select 'a\\x00b'::blob bl, 'plain'::blob p", 5);
        let rs = r.result.unwrap();
        assert_eq!(rs.columns[0].type_name, "BLOB");
        assert_eq!(rs.rows[0][0].as_deref(), Some("a\\x00b"));
        assert_eq!(rs.rows[0][1].as_deref(), Some("plain"));
    }
}
