// Lightweight SQL lexing for editor features. Mirrors the statement splitting
// rules in core/src/split.rs so the editor and the engine agree on boundaries.

export type TokenType = "word" | "qident" | "string" | "number" | "punct" | "comment" | "dollar" | "param";

export interface Token {
  type: TokenType;
  text: string;
  start: number;
  end: number;
}

const isIdentStart = (c: string) => /[A-Za-z_]/.test(c) || c.charCodeAt(0) > 127;
const isIdentChar = (c: string) => /[A-Za-z0-9_$]/.test(c) || c.charCodeAt(0) > 127;

export function tokenize(sql: string): Token[] {
  const out: Token[] = [];
  const n = sql.length;
  let i = 0;
  const push = (type: TokenType, start: number, end: number) =>
    out.push({ type, text: sql.slice(start, end), start, end });

  while (i < n) {
    const c = sql[i];
    const s = i;
    if (/\s/.test(c)) {
      i++;
    } else if (c === "-" && sql[i + 1] === "-") {
      while (i < n && sql[i] !== "\n") i++;
      push("comment", s, i);
    } else if (c === "/" && sql[i + 1] === "*") {
      let depth = 1;
      i += 2;
      while (i < n && depth > 0) {
        if (sql[i] === "/" && sql[i + 1] === "*") {
          depth++;
          i += 2;
        } else if (sql[i] === "*" && sql[i + 1] === "/") {
          depth--;
          i += 2;
        } else i++;
      }
      push("comment", s, i);
    } else if (c === "'") {
      const prev = out[out.length - 1];
      const escapes = !!prev && prev.type === "word" && prev.end === s && /^[eE]$/.test(prev.text);
      i = skipQuoted(sql, i, "'", escapes);
      push("string", s, i);
    } else if (c === '"') {
      i = skipQuoted(sql, i, '"', false);
      push("qident", s, i);
    } else if (c === "$") {
      const m = /^\$([A-Za-z_][A-Za-z0-9_]*)?\$/.exec(sql.slice(i, i + 256));
      const prevIsIdent = i > 0 && /[A-Za-z0-9_]/.test(sql[i - 1]);
      if (m && !prevIsIdent) {
        const tag = m[0];
        const close = sql.indexOf(tag, i + tag.length);
        i = close < 0 ? n : close + tag.length;
        push("dollar", s, i);
      } else {
        i++;
        while (i < n && /[A-Za-z0-9_]/.test(sql[i])) i++;
        push("param", s, i);
      }
    } else if (/[0-9]/.test(c) || (c === "." && /[0-9]/.test(sql[i + 1] ?? ""))) {
      while (i < n && /[0-9._eE]/.test(sql[i])) i++;
      push("number", s, i);
    } else if (isIdentStart(c)) {
      while (i < n && isIdentChar(sql[i])) i++;
      push("word", s, i);
    } else if (c === ":" && (sql[i + 1] === ":" || sql[i + 1] === "=")) {
      i += 2;
      push("punct", s, i);
    } else {
      i++;
      push("punct", s, i);
    }
  }
  return out;
}

function skipQuoted(sql: string, i: number, q: string, backslash: boolean): number {
  const n = sql.length;
  i++;
  while (i < n) {
    if (backslash && sql[i] === "\\") {
      i += 2;
      continue;
    }
    if (sql[i] === q) {
      if (sql[i + 1] === q) {
        i += 2;
        continue;
      }
      return i + 1;
    }
    i++;
  }
  return n;
}

export interface Span {
  start: number;
  end: number;
}

/** Non-empty statements, trimmed, without the trailing semicolon. */
export function splitStatements(sql: string, tokens = tokenize(sql)): Span[] {
  const out: Span[] = [];
  let start = -1;
  let end = -1;
  for (const t of tokens) {
    if (t.type === "punct" && t.text === ";") {
      if (start >= 0) out.push({ start, end });
      start = -1;
      continue;
    }
    if (t.type === "comment") continue;
    if (start < 0) start = t.start;
    end = t.end;
  }
  if (start >= 0) out.push({ start, end });
  return out;
}

/**
 * The statement to run when nothing is selected: the one containing `offset`
 * (a cursor at the very end of a statement still counts), otherwise the
 * nearest one before it (cursor on a blank line or after the `;`), otherwise
 * the first one after it. Undefined only when the page has no statements.
 */
export function statementToRun(sql: string, offset: number, tokens = tokenize(sql)): Span | undefined {
  const spans = splitStatements(sql, tokens);
  let before: Span | undefined;
  for (const s of spans) {
    if (s.start <= offset && offset <= s.end) return s;
    if (s.end < offset) before = s;
    else break;
  }
  return before ?? spans[0];
}

/** Bounds of the region between semicolons that contains `offset`. */
export function statementRegionAt(sql: string, offset: number, tokens = tokenize(sql)): Span {
  let start = 0;
  let end = sql.length;
  for (const t of tokens) {
    if (t.type !== "punct" || t.text !== ";") continue;
    if (t.end <= offset) start = t.end;
    else {
      end = t.start;
      break;
    }
  }
  return { start, end };
}

/** True when `offset` sits inside a string, quoted identifier or comment. */
export function inLiteralOrComment(tokens: Token[], offset: number): boolean {
  for (const t of tokens) {
    if (t.start >= offset) break;
    if (offset < t.end || (offset === t.end && unterminated(t))) {
      return t.type === "string" || t.type === "comment" || t.type === "dollar";
    }
  }
  return false;
}

function unterminated(t: Token): boolean {
  if (t.type === "comment") return t.text.startsWith("--");
  if (t.type === "string") return t.text.length < 2 || !t.text.endsWith("'");
  return false;
}

export function identValue(t: Token): string {
  if (t.type !== "qident") return t.text;
  const body = t.text.endsWith('"') && t.text.length > 1 ? t.text.slice(1, -1) : t.text.slice(1);
  return body.replace(/""/g, '"');
}

const isIdent = (t: Token | undefined): t is Token => !!t && (t.type === "word" || t.type === "qident");
const isPunct = (t: Token | undefined, p: string) => !!t && t.type === "punct" && t.text === p;
const kw = (t: Token | undefined) => (t && t.type === "word" ? t.text.toLowerCase() : "");

// Words that can follow a table reference but are not aliases.
const NOT_ALIAS = new Set(
  (
    "where on using join left right inner outer full cross natural group order limit offset having union except " +
    "intersect window qualify set values returning select from positional asof anti semi lateral sample " +
    "tablesample pivot unpivot by and or as with default"
  ).split(" "),
);

export interface TableRef {
  parts: string[];
  alias?: string;
}

/** Tables referenced after FROM / JOIN / UPDATE / INTO / TABLE, with aliases. */
export function tableRefs(tokens: Token[]): TableRef[] {
  const code = tokens.filter((t) => t.type !== "comment");
  const refs: TableRef[] = [];
  for (let i = 0; i < code.length; i++) {
    const k = kw(code[i]);
    if (!["from", "join", "update", "into", "table", "describe", "summarize"].includes(k)) continue;
    let j = i + 1;
    for (;;) {
      if (!isIdent(code[j]) || NOT_ALIAS.has(kw(code[j]))) break;
      const parts = [identValue(code[j])];
      j++;
      while (isPunct(code[j], ".") && isIdent(code[j + 1])) {
        parts.push(identValue(code[j + 1]));
        j += 2;
      }
      if (isPunct(code[j], "(")) break; // table function: its columns are unknown
      let alias: string | undefined;
      if (kw(code[j]) === "as" && isIdent(code[j + 1])) {
        alias = identValue(code[j + 1]);
        j += 2;
      } else if (isIdent(code[j]) && !NOT_ALIAS.has(kw(code[j]))) {
        alias = identValue(code[j]);
        j++;
      }
      refs.push({ parts, alias });
      if (k === "from" && isPunct(code[j], ",")) {
        j++;
        continue;
      }
      break;
    }
  }
  return refs;
}

export interface CallContext {
  name: string;
  qualifier: string[];
  argIndex: number;
  /** Offset of the opening parenthesis. */
  openParen: number;
}

const NOT_CALLS = new Set(["in", "exists", "over", "filter", "within", "not", "values", "using", "as"]);

/** Innermost function call whose argument list contains `offset`. */
export function enclosingCall(tokens: Token[], offset: number): CallContext | undefined {
  const stack: (CallContext | null)[] = [];
  const code = tokens.filter((t) => t.type !== "comment" && t.start < offset);
  for (let i = 0; i < code.length; i++) {
    const t = code[i];
    if (isPunct(t, "(")) {
      const prev = code[i - 1];
      if (isIdent(prev) && !NOT_ALIAS.has(kw(prev)) && !NOT_CALLS.has(kw(prev))) {
        const qualifier: string[] = [];
        let k = i - 2;
        while (isPunct(code[k], ".") && isIdent(code[k - 1])) {
          qualifier.unshift(identValue(code[k - 1]));
          k -= 2;
        }
        stack.push({ name: identValue(prev), qualifier, argIndex: 0, openParen: t.start });
      } else {
        stack.push(null);
      }
    } else if (isPunct(t, ")")) {
      stack.pop();
    } else if (isPunct(t, ",") && stack.length) {
      const top = stack[stack.length - 1];
      if (top) top.argIndex++;
    }
  }
  // Inside a bare parenthesised group there is no call to describe.
  return stack.length ? (stack[stack.length - 1] ?? undefined) : undefined;
}

export interface CursorContext {
  /** Identifier parts before the word being typed, e.g. ["s", "t"] for `s.t.co|`. */
  qualifier: string[];
  /** Partial word under the cursor. */
  prefix: string;
  /** Last clause keyword before the cursor (lowercase). */
  keyword: string;
  /** Cursor follows `::`. */
  afterCast: boolean;
  /** Lowercased text of the code token before the word being typed. */
  prevToken: string;
}

const KEYWORD_CONTEXTS = new Set(
  (
    "select from join where on using group by order having limit update set into table values describe summarize " +
    "attach use pragma call install load returning qualify window with"
  ).split(" "),
);

export function cursorContext(tokens: Token[], offset: number): CursorContext {
  const code = tokens.filter((t) => t.type !== "comment" && t.start < offset);
  let idx = code.length - 1;
  let prefix = "";
  const last = code[idx];
  if (last && isIdent(last) && last.end >= offset) {
    prefix = last.type === "qident" ? last.text.slice(1, offset - last.start) : last.text.slice(0, offset - last.start);
    idx--;
  }
  const qualifier: string[] = [];
  while (isPunct(code[idx], ".") && isIdent(code[idx - 1])) {
    qualifier.unshift(identValue(code[idx - 1]));
    idx -= 2;
  }
  const afterCast = isPunct(code[idx], "::");
  const prevToken = code[idx] ? code[idx].text.toLowerCase() : "";
  let keyword = "";
  for (let k = idx; k >= 0; k--) {
    const w = kw(code[k]);
    if (w && KEYWORD_CONTEXTS.has(w)) {
      keyword = w === "by" && kw(code[k - 1]) ? kw(code[k - 1]) : w;
      break;
    }
  }
  return { qualifier, prefix, keyword, afterCast, prevToken };
}

const CATALOG_VERBS = new Set([
  "create", "drop", "alter", "attach", "detach", "use", "load", "install", "set", "reset",
  "import", "comment", "copy", "call", "pragma", "force",
]);

/** Whether running `sql` may change what the catalog contains. */
export function mayChangeCatalog(sql: string): boolean {
  const tokens = tokenize(sql);
  return splitStatements(sql, tokens).some((s) => {
    const first = tokens.find((t) => t.start >= s.start && t.type === "word");
    return !!first && CATALOG_VERBS.has(first.text.toLowerCase());
  });
}

const SIMPLE_IDENT = /^[a-z_][a-z0-9_]*$/;

export function quoteIdent(name: string, reserved: Set<string>): string {
  if (SIMPLE_IDENT.test(name) && !reserved.has(name)) return name;
  return `"${name.replace(/"/g, '""')}"`;
}
