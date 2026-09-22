# Terminal mode research and proposed architecture

## Product goal

Terminal mode should be another pad type inside the same Quackpad window. A
terminal pad inherits an explicit, persisted working directory from the pad
that created it, shows muted inline suggestions accepted with Tab, and records
submitted commands and output. The common use case is working with agent CLIs,
so the design must include a PTY-backed interactive path. A relational ShellFS
command pipe is useful for explicit noninteractive commands, but cannot satisfy
interactive chat by itself.

Nothing in this document is implemented or runtime-tested. It is a bounded
proposal based on current upstream documentation.

## Autocomplete candidates

Terminal Trove's shell catalog highlights fish-style suggestions as the useful
interaction model and lists history tools such as Atuin and hstr. [Terminal
Trove](https://terminaltrove.com/categories/shells/)

| Candidate | Current upstream shape | Completion source and embedding fit | Quackpad fit |
| --- | --- | --- | --- |
| fish | Active shell, GPL-2.0, macOS support. [fish](https://github.com/fish-shell/fish-shell) | History, paths and `complete` definitions. Conditions and argument expansion may run commands. [Completion docs](https://fishshell.com/docs/current/completions.html) | UX reference only; do not evaluate fish completion scripts while typing. |
| zsh-autosuggestions | ZLE plugin, MIT, macOS install documented. [Project](https://github.com/zsh-users/zsh-autosuggestions) | History suggestions and an optional completion strategy using `zpty`. | The local history behavior is reproducible, but the plugin assumes a live zsh editor. |
| Carapace | Multi-shell Go binary, MIT. [Project](https://github.com/carapace-sh/carapace-bin) | Go completers, YAML specs and bridges to other completion systems. | Best later argument-completion candidate if version-pinned and limited to audited static specs. Dynamic completers need a separate execution policy. |
| Inshellisense | Terminal-native Node application, MIT, macOS support. [Project](https://github.com/microsoft/inshellisense) | Owns terminal input and PTY behavior and uses Fig command specs. [Package](https://github.com/microsoft/inshellisense/blob/main/package.json) | Poor embedding fit because Quackpad already owns Monaco and pad state. |
| Atuin | Active shell-history product with cwd, exit-code and duration capture. [Integration docs](https://github.com/atuinsh/atuin/blob/main/docs/docs/guide/shell-integration.md) | History search rather than argument grammar. | Useful model, but Quackpad should keep per-pad history instead of depending on global hooks or sync. |

The first autocomplete slice should use Quackpad's own terminal-run history.
For the same canonical cwd, prefix-match prior submitted commands, rank by
recency and frequency, render only the remaining suffix, accept with Tab and
dismiss with Esc. Typing must not spawn a process. Argument completion is a
separate capability because it requires shell parsing and can trigger dynamic
lookups for paths, Git refs, services or cloud resources.

## Two execution paths

### Relational commands through ShellFS

ShellFS treats a filename ending in `|` as a command and exposes stdout to an
ordinary DuckDB reader; it does not add a special `read_csv` overload.
[ShellFS](https://github.com/Query-farm/shellfs) [DuckDB community
entry](https://duckdb.org/community_extensions/extensions/shellfs)

ShellFS uses `popen()`. On macOS that means `/bin/sh -c`, inherited process cwd,
stdout as the read stream and the child status from `pclose`. It has no direct
cwd or stderr parameter. [Apple
`popen(3)`](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/popen.3.html)

The proposed boundary therefore uses a bundled envelope helper. The native
side writes a private request file containing the canonical cwd and submitted
command. The ShellFS command string contains only the fixed helper path and an
opaque, strictly validated request identifier. The helper changes directory,
then launches `/bin/zsh -f -c <command>` using an argument-vector API. `-f`
requests zsh's no-RCS mode and `-c` runs the submitted command; this
intentionally does not use login-shell `-l`. The exact startup files and
environment observed on macOS, plus the quoting boundary, require a dedicated
test before implementation. [zsh invocation](https://zsh.sourceforge.io/Doc/Release/Invocation.html)

The helper captures stdout, stderr, exit status and elapsed time and emits an
RFC-CSV envelope:

```text
seq,kind,data_b64,exit_code,elapsed_ms
1,stdout,SGVsbG8K,,
2,stderr,V2FybmluZwo=,,
3,exit,,7,14
```

It exits zero after emitting a valid `exit` row, including when the submitted
command failed. A helper failure remains a visible DuckDB/ShellFS error. Base64
keeps arbitrary bytes, commas and newlines from corrupting the CSV relation.
Execution stays on Quackpad's local DuckDB target; a remote Quack server cannot
meaningfully run against the Mac pad's cwd.

Conceptually, the persistent session reads:

```sql
FROM read_csv(
  '<fixed helper> <opaque request id> {allowed_exit_codes=0}|',
  header = true,
  columns = {
    'seq': 'BIGINT',
    'kind': 'VARCHAR',
    'data_b64': 'VARCHAR',
    'exit_code': 'INTEGER',
    'elapsed_ms': 'BIGINT'
  }
);
```

### Interactive agent chats through a PTY

Claude, Codex and similar interactive CLIs need terminal control, resize
events, raw keystrokes and prompts. A pipe-backed `read_csv` call does not
provide those facilities. The terminal pad should therefore remain runner
neutral: it can use the relational runner for explicit noninteractive commands
and a later PTY runner for interactive agent chats in the same cwd and pad
history. Noninteractive modes such as `codex exec` may eventually return
structured records, but they do not replace the requested interactive chat
experience. [Codex CLI](https://learn.chatgpt.com/docs/codex/cli)

## Proposed contracts

```ts
type TerminalSuggestionRequest = {
  pad_id: string;
  cwd: string;
  text: string;
  cursor_utf16: number;
  limit: 1;
};

type TerminalSuggestionResponse = {
  replace_start_utf16: number;
  replace_end_utf16: number;
  suffix: string;
  source: "quackpad_history";
  history_run_id: string;
} | null;

type TerminalRunRequest = {
  pad_id: string;
  revision: number;
  cwd: string;
  command: string;
  runner: "shellfs_relation" | "pty";
};

type TerminalRunAccepted = {
  run_id: string;
  target: "local";
  runner: "shellfs_relation" | "pty";
};
```

For the ShellFS runner, the recorded run also stores the generated SQL and
relation schema. A PTY run instead records session identity, dimensions,
transcript chunks and terminal exit without pretending those bytes are CSV.

## Acceptance checks before implementation claims

- A terminal pad created from `/repo/a` runs `pwd` there even if Quackpad was
  launched elsewhere.
- Typing `git st` shows only a local history suffix; Tab accepts it, Esc
  dismisses it and typing spawns no process.
- An explicit ShellFS submission yields relation rows for stdout, stderr,
  elapsed time and a nonzero command exit.
- Binary output and embedded commas/newlines round-trip through `data_b64`.
- The `/bin/zsh -f -c` boundary records which startup configuration, if any,
  is read and proves the request cannot inject into ShellFS's outer command
  string executed by `/bin/sh -c`.
- The PTY path launches and resumes an interactive agent chat in the inherited
  cwd, handles resize and raw input, and records a cancellable session.
- Cancellation terminates the submitted process group and descendants for both
  runners; ShellFS documentation alone does not establish this.
- `cd` persistence is explicit: either update the pad's persisted cwd through a
  reviewed action or keep each relational run isolated. Do not infer cwd from
  the Tauri process.
