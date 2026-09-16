//! Splits a SQL script into statements the same way DuckDB's tokenizer would
//! see them: semicolons inside strings, quoted identifiers, comments and
//! dollar-quoted bodies do not end a statement.

/// Byte range of one statement, trimmed of surrounding whitespace and the
/// terminating semicolon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

pub fn split_statements(sql: &str) -> Vec<Span> {
    let b = sql.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    let mut i = 0;
    // First byte of real (non-comment, non-space) content in the current statement.
    let mut content_start: Option<usize> = None;
    let mut content_end = 0;

    let mark = |s: usize, e: usize, cs: &mut Option<usize>, ce: &mut usize| {
        if cs.is_none() {
            *cs = Some(s);
        }
        *ce = e;
    };

    while i < n {
        let c = b[i];
        match c {
            b';' => {
                if let Some(cs) = content_start {
                    out.push(Span { start: cs, end: content_end });
                }
                content_start = None;
                i += 1;
            }
            b'-' if i + 1 < n && b[i + 1] == b'-' => {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < n && b[i + 1] == b'*' => {
                // Postgres-style block comments nest.
                let mut depth = 1;
                i += 2;
                while i < n && depth > 0 {
                    if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if b[i] == b'*' && i + 1 < n && b[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'\'' => {
                let s = i;
                // E'...' strings honour backslash escapes.
                let escapes = s > 0 && (b[s - 1] == b'e' || b[s - 1] == b'E') && !is_ident_char_before(b, s - 1);
                i = skip_quoted(b, i, b'\'', escapes);
                mark(s, i, &mut content_start, &mut content_end);
            }
            b'"' => {
                let s = i;
                i = skip_quoted(b, i, b'"', false);
                mark(s, i, &mut content_start, &mut content_end);
            }
            b'$' => {
                let s = i;
                if let Some(tag_end) = dollar_tag(b, i) {
                    let tag = &b[i..=tag_end];
                    let mut j = tag_end + 1;
                    let mut closed = n;
                    while j < n {
                        if b[j] == b'$' && b[j..].starts_with(tag) {
                            closed = j + tag.len();
                            break;
                        }
                        j += 1;
                    }
                    i = closed;
                } else {
                    i += 1;
                }
                mark(s, i, &mut content_start, &mut content_end);
            }
            c if c.is_ascii_whitespace() => i += 1,
            _ => {
                let s = i;
                // Advance one UTF-8 character.
                i += utf8_len(c);
                mark(s, i, &mut content_start, &mut content_end);
            }
        }
    }
    if let Some(cs) = content_start {
        out.push(Span { start: cs, end: content_end });
    }
    out
}

fn is_ident_char_before(b: &[u8], idx: usize) -> bool {
    idx > 0 && (b[idx - 1].is_ascii_alphanumeric() || b[idx - 1] == b'_')
}

fn skip_quoted(b: &[u8], mut i: usize, q: u8, backslash: bool) -> usize {
    let n = b.len();
    i += 1;
    while i < n {
        if backslash && b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == q {
            if i + 1 < n && b[i + 1] == q {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    n
}

/// If a dollar-quote tag (`$$` or `$name$`) starts at `i`, returns the index of
/// its closing `$`. `$1`-style parameters are not tags.
fn dollar_tag(b: &[u8], i: usize) -> Option<usize> {
    if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
        return None;
    }
    let mut j = i + 1;
    if j < b.len() && b[j].is_ascii_digit() {
        return None;
    }
    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
        j += 1;
    }
    (j < b.len() && b[j] == b'$').then_some(j)
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// Converts a byte offset into a UTF-16 code-unit offset, which is what the
/// editor (JavaScript strings) uses.
pub fn utf16_offset(s: &str, byte: usize) -> usize {
    s[..byte].chars().map(char::len_utf16).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(sql: &str) -> Vec<&str> {
        split_statements(sql).iter().map(|s| &sql[s.start..s.end]).collect()
    }

    #[test]
    fn basic() {
        assert_eq!(parts("select 1; select 2;"), vec!["select 1", "select 2"]);
        assert_eq!(parts("  select 1  "), vec!["select 1"]);
        assert_eq!(parts(";;\n;"), Vec::<&str>::new());
    }

    #[test]
    fn strings_and_identifiers() {
        assert_eq!(parts("select 'a;b', 'it''s;'; select 2"), vec!["select 'a;b', 'it''s;'", "select 2"]);
        assert_eq!(parts(r#"select "we;ird" from t; select 1"#), vec![r#"select "we;ird" from t"#, "select 1"]);
        assert_eq!(parts(r"select E'a\';b'; select 1"), vec![r"select E'a\';b'", "select 1"]);
        // A plain string keeps backslashes literal, so the quote closes it.
        assert_eq!(parts(r"select 'a\'; select 1"), vec![r"select 'a\'", "select 1"]);
    }

    #[test]
    fn comments() {
        assert_eq!(parts("-- only a comment;\n"), Vec::<&str>::new());
        assert_eq!(parts("select 1 -- trailing; not a split\n; select 2"), vec!["select 1", "select 2"]);
        assert_eq!(parts("/* a; /* nested; */ still; */ select 1; select 2"), vec!["select 1", "select 2"]);
        assert_eq!(parts("select 1; -- done"), vec!["select 1"]);
    }

    #[test]
    fn dollar_quotes() {
        assert_eq!(
            parts("create macro m() as $$ select 1; $$; select 2"),
            vec!["create macro m() as $$ select 1; $$", "select 2"]
        );
        assert_eq!(parts("select $tag$ a;$$;b $tag$; select 2"), vec!["select $tag$ a;$$;b $tag$", "select 2"]);
        assert_eq!(parts("prepare p as select $1; execute p(3)"), vec!["prepare p as select $1", "execute p(3)"]);
    }

    #[test]
    fn unicode_offsets() {
        let sql = "select 'é😀'; select 2";
        let spans = split_statements(sql);
        assert_eq!(&sql[spans[1].start..spans[1].end], "select 2");
        assert_eq!(utf16_offset(sql, spans[1].start), "select 'é😀'; ".encode_utf16().count());
    }
}
