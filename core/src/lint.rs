//! Live diagnostics from DuckDB itself. Each statement is prepared (local
//! session) or EXPLAINed (Quack server) without being executed, so parse
//! errors, unknown tables/columns and wrong function arguments are reported
//! exactly as a run would report them.

use std::collections::HashMap;
use std::sync::OnceLock;

use duckdb::Connection;
use regex::Regex;
use serde::Serialize;

use crate::engine::err_text;
use crate::source::{clean_error, wrap, Target};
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
        if skipped(text) {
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
        let severity = if message.starts_with("Parser Error") { Severity::Error } else { Severity::Warning };
        let (start, end) = locate(&message, sql, *span, matches!(target, Target::Remote { .. }));
        out.push(Diagnostic {
            severity,
            message: headline(&message),
            start: utf16_offset(sql, start),
            end: utf16_offset(sql, end),
        });
    }
    out
}

fn check(conn: &Connection, target: &Target, text: &str) -> Result<(), String> {
    match target {
        Target::Local => conn.prepare(text).map(|_| ()).map_err(err_text),
        Target::Remote { .. } => {
            let q = wrap(target, &format!("EXPLAIN {text}"));
            let mut stmt = conn.prepare(&q).map_err(|e| clean_error(target, err_text(e)))?;
            stmt.execute([]).map(|_| ()).map_err(|e| clean_error(target, err_text(e)))
        }
    }
}

fn first_word(text: &str) -> String {
    let code = strip_leading_comments(text);
    code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .find(|w| !w.is_empty())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn strip_leading_comments(mut s: &str) -> &str {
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

fn skipped(text: &str) -> bool {
    // Binding a quack_* table function contacts the server, and EXPLAIN of an
    // EXPLAIN is pointless.
    let verb = first_word(text);
    SKIPPED_VERBS.contains(&verb.as_str())
        || verb == "explain"
        || verb == "summarize"
        || text.to_ascii_lowercase().contains("quack_")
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

/// First line of the message plus DuckDB's hint lines, without the LINE/caret
/// context (the editor shows the location itself).
fn headline(message: &str) -> String {
    let body = message.split("\n\nLINE ").next().unwrap_or(message);
    body.trim_end().to_string()
}

/// Byte range of the offending token, from DuckDB's `LINE n:` + caret context.
/// Falls back to the whole statement.
fn locate(message: &str, sql: &str, span: Span, explained: bool) -> (usize, usize) {
    let whole = (span.start, span.end);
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
    fn unicode_offsets() {
        let e = engine();
        let d = run_lint(&e, "select 'é😀' as x;\nselect nope from t");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].2, "nope");
    }
}
