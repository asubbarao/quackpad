//! Live diagnostics from the engine that will run the statement, without
//! executing it: the local session prepares it, a Quack server EXPLAINs it,
//! and Postgres/MySQL prepare it through their passthrough query function
//! (which only issues a server-side PREPARE). Parse errors, unknown
//! tables/columns and wrong function arguments are reported exactly as a run
//! would report them.

use std::collections::HashMap;
use std::sync::OnceLock;

use duckdb::Connection;
use regex::Regex;
use serde::Serialize;

use crate::engine::err_text;
use crate::source::{clean_error, first_word, returns_rows, strip_leading_comments, wrap, wrap_query, Remote, Target};
use crate::split::{split_statements, utf16_offset, Span};

#[derive(Debug, Serialize, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Serialize, Clone)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: String,
    /// UTF-16 offsets into the linted text.
    pub start: usize,
    pub end: usize,
}

/// Statement kinds that are not checked: binding them can have side effects
/// or they are not plannable through EXPLAIN.
const SKIPPED_VERBS: &[&str] = &[
    "set", "reset", "use", "attach", "detach", "install", "load", "pragma", "call", "checkpoint",
    "force", "vacuum", "export", "import", "begin", "start", "commit", "end", "rollback", "abort",
    "copy", "prepare", "execute", "deallocate",
];

/// Caches results per (target, statement) until the catalog may have changed.
#[derive(Default)]
pub struct LintCache {
    entries: HashMap<(String, String), Option<String>>,
}

impl LintCache {
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

pub fn lint(conn: &Connection, target: &Target, sql: &str, cache: &mut LintCache) -> Vec<Diagnostic> {
    let spans = split_statements(sql);
    let mut out = Vec::new();
    for (i, span) in spans.iter().enumerate() {
        let text = &sql[span.start..span.end];
        if skipped(target, text) {
            continue;
        }
        let key = (target.label(), text.to_string());
        let error = match cache.entries.get(&key) {
            Some(e) => e.clone(),
            None => {
                let e = check(conn, target, text).err();
                cache.entries.insert(key, e.clone());
                e
            }
        };
        let Some(message) = error else { continue };
        if created_earlier(&message, &spans[..i], sql) {
            continue;
        }
        let severity = if is_syntax_error(&message) { Severity::Error } else { Severity::Warning };
        let explained = target.kind() == Some(Remote::Quack);
        let (start, end) = locate(&message, sql, *span, explained);
        out.push(Diagnostic {
            severity,
            message: headline(&message),
            start: utf16_offset(sql, start),
            end: utf16_offset(sql, end),
        });
    }
    out
}

fn is_syntax_error(message: &str) -> bool {
    message.starts_with("Parser Error")
        || message.contains("syntax error")
        || message.contains("You have an error in your SQL syntax")
}

fn check(conn: &Connection, target: &Target, text: &str) -> Result<(), String> {
    let fail = |e: duckdb::Error| clean_error(target, text, err_text(e));
    match target.kind() {
        None => conn.prepare(text).map(|_| ()).map_err(err_text),
        // Binding quack_query_by_name runs the query on the server, so only an
        // EXPLAIN is safe to send.
        Some(Remote::Quack) => {
            let q = wrap(target, &format!("EXPLAIN {text}"));
            let mut stmt = conn.prepare(&q).map_err(|e| clean_error(target, &format!("EXPLAIN {text}"), err_text(e)))?;
            stmt.execute([]).map(|_| ()).map_err(|e| clean_error(target, &format!("EXPLAIN {text}"), err_text(e)))
        }
        // Preparing postgres_query/mysql_query only prepares on the server.
        Some(Remote::Postgres | Remote::Mysql) => conn.prepare(&wrap_query(target, text)).map(|_| ()).map_err(fail),
    }
}

fn skipped(target: &Target, text: &str) -> bool {
    // Binding a quack_* table function contacts the server, and EXPLAIN of an
    // EXPLAIN is pointless.
    let verb = first_word(text);
    if SKIPPED_VERBS.contains(&verb.as_str())
        || verb == "explain"
        || verb == "summarize"
        || text.to_ascii_lowercase().contains("quack_")
    {
        return true;
    }
    match target.kind() {
        // Only row-returning statements can be prepared through the query
        // functions; anything else would be reported as "no fields returned".
        Some(Remote::Postgres | Remote::Mysql) => !returns_rows(text),
        _ => false,
    }
}

fn missing_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:table|view|schema|macro|function|type|sequence)(?: function)? with name "?([^"\s!]+)"? does not exist"#)
            .unwrap()
    })
}

/// A "does not exist" error is expected when an earlier statement on the page
/// creates the object and has not been run yet.
fn created_earlier(message: &str, before: &[Span], sql: &str) -> bool {
    let Some(caps) = missing_name_re().captures(message) else { return false };
    let name = caps[1].rsplit('.').next().unwrap_or(&caps[1]).to_ascii_lowercase();
    let pattern = format!(
        r#"(?is)^\s*create\s+(?:or\s+replace\s+)?(?:temp\s+|temporary\s+)?(?:table|view|schema|macro|function|type|sequence)\s+(?:if\s+not\s+exists\s+)?(?:[\w"]+\.){{0,2}}"?{}"?\b"#,
        regex::escape(&name)
    );
    let Ok(re) = Regex::new(&pattern) else { return false };
    before.iter().any(|s| re.is_match(strip_leading_comments(&sql[s.start..s.end])))
}

/// The message without the `LINE n:` excerpt and its caret line (the editor
/// shows the location itself); hint lines are kept.
fn headline(message: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut skip_caret = false;
    for line in message.lines() {
        if skip_caret {
            skip_caret = false;
            if line.trim() == "^" {
                continue;
            }
        }
        if line.starts_with("LINE ") {
            skip_caret = true;
            continue;
        }
        out.push(line);
    }
    let mut text = out.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text.trim_end().to_string()
}

fn quoted_re() -> &'static [Regex; 2] {
    static RE: OnceLock<[Regex; 2]> = OnceLock::new();
    RE.get_or_init(|| {
        [
            // MySQL: ... near 'selec 1' at line 1
            Regex::new(r"near '((?s).*?)' at line (\d+)").unwrap(),
            // A quoted name in the message: column "x", column 'x', Table 'db.x'
            Regex::new(r#"(?:column|table|function|name|identifier|relation)\s+["'`]([^"'`]+)["'`]"#).unwrap(),
        ]
    })
}

/// Byte range of the offending token: DuckDB/Postgres `LINE n:` + caret,
/// MySQL's `near '...' at line n`, or the first word-boundary match of a name
/// quoted in the message. Falls back to the whole statement.
fn locate(message: &str, sql: &str, span: Span, explained: bool) -> (usize, usize) {
    let whole = (span.start, span.end);
    if !message.lines().any(|l| l.starts_with("LINE ")) {
        return locate_by_text(message, sql, span).unwrap_or(whole);
    }
    let lines: Vec<&str> = message.lines().collect();
    let Some(li) = lines.iter().rposition(|l| l.starts_with("LINE ")) else { return whole };
    let header = lines[li];
    let Some(colon) = header.find(": ") else { return whole };
    let Ok(line_no) = header[5..colon].trim().parse::<usize>() else { return whole };
    let prefix = colon + 2;
    let snippet = &header[prefix..];
    let Some(caret_line) = lines.get(li + 1) else { return whole };
    let Some(caret) = caret_line.find('^') else { return whole };
    let Some(mut col) = caret.checked_sub(prefix) else { return whole };

    let stmt = &sql[span.start..span.end];
    let mut line_start = 0;
    for _ in 1..line_no {
        match stmt[line_start..].find('\n') {
            Some(i) => line_start += i + 1,
            None => return whole,
        }
    }
    let line_end = stmt[line_start..].find('\n').map_or(stmt.len(), |i| line_start + i);
    let line = &stmt[line_start..line_end];

    // DuckDB elides long lines with "..." around the caret; find where the
    // shown excerpt starts in the real line.
    let mut excerpt_start = 0;
    if let Some(rest) = snippet.strip_prefix("...") {
        // A tail excerpt (no trailing "...") is anchored at the line end, which
        // stays unambiguous even when the line repeats itself.
        let found = match rest.strip_suffix("...") {
            None => {
                let (l, b) = (line.trim_end(), rest.trim_end());
                l.ends_with(b).then(|| l.len() - b.len())
            }
            Some(body) if !body.is_empty() => line.find(body),
            Some(_) => None,
        };
        let Some(found) = found else { return whole };
        excerpt_start = found;
        col = col.saturating_sub(3);
    } else if explained && line_no == 1 {
        // The server saw "EXPLAIN " in front of the first line.
        col = col.saturating_sub("EXPLAIN ".len());
    }
    let at = excerpt_start + col;
    if at > line.len() || !line.is_char_boundary(at) {
        return whole;
    }
    let token_len = line[at..]
        .char_indices()
        .find(|(_, c)| !(c.is_alphanumeric() || *c == '_' || *c == '.' || *c == '"'))
        .map_or(line.len() - at, |(i, _)| i)
        .max(line[at..].chars().next().map_or(0, char::len_utf8));
    let start = span.start + line_start + at;
    (start, start + token_len)
}

fn locate_by_text(message: &str, sql: &str, span: Span) -> Option<(usize, usize)> {
    let stmt = &sql[span.start..span.end];
    let [near, quoted] = quoted_re();
    if let Some(c) = near.captures(message) {
        let text = c[1].trim_end();
        let line_no: usize = c[2].parse().ok()?;
        let line_start = stmt.split_inclusive('\n').take(line_no - 1).map(str::len).sum::<usize>();
        let at = stmt[line_start..].find(text).map(|i| line_start + i)?;
        let len = text.find(|ch: char| ch.is_whitespace()).unwrap_or(text.len()).max(1);
        return Some((span.start + at, span.start + at + len));
    }
    let name = quoted.captures(message)?[1].rsplit('.').next()?.to_string();
    let word = Regex::new(&format!(r#"(?i)(^|[^\w"`])["`]?({})["`]?($|[^\w])"#, regex::escape(&name))).ok()?;
    let m = word.captures(stmt)?.get(2)?;
    Some((span.start + m.start(), span.start + m.end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;

    fn run_lint(e: &Engine, sql: &str) -> Vec<(Severity, String, String)> {
        let mut cache = LintCache::default();
        lint(e.connection(), &Target::Local, sql, &mut cache)
            .into_iter()
            .map(|d| {
                let chars: Vec<u16> = sql.encode_utf16().collect();
                let text = String::from_utf16(&chars[d.start..d.end]).unwrap();
                (d.severity, d.message, text)
            })
            .collect()
    }

    fn engine() -> Engine {
        let e = Engine::open_in_memory().unwrap();
        e.connection()
            .execute_batch(
                "SET autoinstall_known_extensions = false; SET autoload_known_extensions = false;
                 create table t(a int, b varchar)",
            )
            .unwrap();
        e
    }

    #[test]
    fn syntax_error_points_at_token() {
        let e = engine();
        let d = run_lint(&e, "select 1;\nselect a fro t");
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].0, Severity::Error);
        assert!(d[0].1.starts_with("Parser Error"), "{}", d[0].1);
        assert_eq!(d[0].2, "t");
    }

    #[test]
    fn unknown_column_on_later_line() {
        let e = engine();
        let d = run_lint(&e, "select a,\n  nope\nfrom t");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].0, Severity::Warning);
        assert_eq!(d[0].2, "nope");
        assert!(!d[0].1.contains("LINE"), "{}", d[0].1);
    }

    #[test]
    fn wrong_function_arguments() {
        let e = engine();
        let d = run_lint(&e, "select abs('x', 2) from t");
        assert_eq!(d.len(), 1);
        assert!(d[0].1.contains("No function matches"), "{}", d[0].1);
        assert_eq!(d[0].2, "abs");
    }

    #[test]
    fn long_line_excerpt() {
        let e = engine();
        let sql = format!("select a, {}1, nope_col from t", "a + ".repeat(30));
        let d = run_lint(&e, &sql);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].2, "nope_col");
        let sql = format!("select {}1 fro t", "a + ".repeat(30));
        let d = run_lint(&e, &sql);
        assert_eq!(d[0].2, "t");
        let sql = format!("select nope_head, {}1 from t", "a + ".repeat(30));
        let d = run_lint(&e, &sql);
        assert_eq!(d[0].2, "nope_head");
    }

    #[test]
    fn objects_created_earlier_on_the_page_are_not_errors() {
        let e = engine();
        let sql = "create table fresh(x int);\nselect x from fresh;\nselect * from truly_missing";
        let d = run_lint(&e, sql);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].2, "truly_missing");
        let d = run_lint(&e, "create or replace temp view v2 as select 1 as one;\nselect one from main.v2");
        assert!(d.is_empty(), "{d:?}");
    }

    #[test]
    fn linting_never_executes() {
        let e = engine();
        let d = run_lint(
            &e,
            "create table made_by_lint(x int); insert into t values (1, 'x'); drop table t; set threads = 1",
        );
        assert!(d.is_empty(), "{d:?}");
        let r = e.run(
            "select (select count(*) from duckdb_tables() where table_name = 'made_by_lint'),
                    (select count(*) from t),
                    current_setting('threads') = 1",
            1,
        );
        assert_eq!(
            r.result.unwrap().rows[0],
            vec![Some("0".into()), Some("0".into()), Some("false".into())],
            "lint must not create, insert, drop or set"
        );
    }

    #[test]
    fn skips_side_effect_statements_and_comments() {
        let e = engine();
        let d = run_lint(&e, "-- note\nattach 'nowhere.db' as x; /* c */ install nonexistent_ext; from quack_query_by_name('x', 'select 1')");
        assert!(d.is_empty(), "{d:?}");
    }

    #[test]
    fn cache_is_used_until_cleared() {
        let e = engine();
        let mut cache = LintCache::default();
        let sql = "select * from later_tbl";
        assert_eq!(lint(e.connection(), &Target::Local, sql, &mut cache).len(), 1);
        e.connection().execute_batch("create table later_tbl(x int)").unwrap();
        assert_eq!(lint(e.connection(), &Target::Local, sql, &mut cache).len(), 1, "cached");
        cache.clear();
        assert!(lint(e.connection(), &Target::Local, sql, &mut cache).is_empty());
    }

    #[test]
    fn locates_without_line_context() {
        let sql = "select 1;\nselect a,\n  nope from t";
        let spans = split_statements(sql);
        let (s, e) = locate("Unknown column 'nope' in 'SELECT'", sql, spans[1], false);
        assert_eq!(&sql[s..e], "nope");
        let sql = "select 1;\nselec 1";
        let spans = split_statements(sql);
        let (s, e) = locate("You have an error in your SQL syntax; check the manual that corresponds to your MariaDB server version for the right syntax to use near 'selec 1' at line 1", sql, spans[1], false);
        assert_eq!(&sql[s..e], "selec");
        let (s, e) = locate("something else entirely", sql, spans[1], false);
        assert_eq!(&sql[s..e], "selec 1");
    }

    #[test]
    fn unicode_offsets() {
        let e = engine();
        let d = run_lint(&e, "select 'é😀' as x;\nselect nope from t");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].2, "nope");
    }
}
