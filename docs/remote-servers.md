# Remote servers

How statements reach an attached database, and why Quack servers are treated
differently. The behavior described for Quack was observed on DuckDB 1.5.5 and
has not been rechecked on 2.0.0.

## Working on a Quack server

Attach the server in the startup SQL (Cmd+,):

```sql
INSTALL quack; LOAD quack;
CREATE SECRET (TYPE quack, TOKEN 'your-token');
ATTACH 'quack:localhost' AS remote;
```

The startup SQL always runs in the local session. Once a Quack database is
attached, Quackpad **sends every statement to that server** with
`quack_query_by_name('remote', …)` instead of querying through the attached
catalog, and autocomplete and the sidebar read the **server's** catalog: all of
its databases and schemas, its macros, and the functions of extensions loaded
on the server. The status bar badge shows where statements run; click it or
press Cmd+Shift+T to switch between the server and the local session.

Why not query through the ATTACH: in DuckDB 1.5.5, scans through a Quack
ATTACH fail for tables outside the `main` schema ("Table with name … does not
exist") and for any query that reads more than one remote table ("Multiple
streaming scans … not supported"). The same statements work when run on the
server via `quack_query`.

Tested against a real Quack server:

- tables in any schema, joins across tables, and server macros all work;
- `SET`, `SET VARIABLE`, temp tables and `USE` persist between runs (one
  server session per Quackpad session);
- tables created on the server show up on the next schema refresh;
- errors come back with the server's `LINE n` pointer and are underlined in
  the right place.

Cancel (Cmd+.) works but only takes effect when the server returns its next
batch of rows, which can take several seconds.

`settings.json` → `"target"` picks the target at launch: `"auto"` (the first
Quack-attached database, else local; the default), `"local"`, or a database
name. Switching with Cmd+Shift+T saves the choice there.

Quackpad packages **stable DuckDB 2.0.0**, with JSON and Parquet built in, as
`Contents/Frameworks/libduckdb.dylib`. The server must use the same release.
The Rust bindings are pinned to `1.20000.0`; their `bundled` feature is disabled
because that crate's bundled source identifies itself as a development build.

## Catalog mode and passthrough mode

There are two ways a statement can reach an attached database.

Both start from the same `ATTACH`, which is setup rather than a mode: it makes
a named local handle, and the two modes differ only in how a query then reaches
the data through it.

**Catalog mode** (the `local` target) runs the statement as typed and reaches
the database through its catalog — `pg.public.orders`. DuckDB does the parsing
and planning, pushing filters and projections down. This is the normal way to
use DuckDB and the right one for Postgres, MySQL, SQLite and DuckDB files.

**Passthrough mode** (target = a database name) hands each statement whole to
the server that owns the data, wrapped in that engine's own execution function
(`quack_query_by_name`, `postgres_query`, `mysql_query`), so the *server's*
parser, planner and session see it. Use it when the SQL is written for that
engine rather than for DuckDB. Quack has no choice: scans through a Quack
`ATTACH` do not handle non-`main` schemas and allow only one remote table per
query, so a Quack database is picked automatically at launch.

The wrappers Quackpad uses take an *attached database name*, so passthrough
needs the ATTACH too. (`quack_query` takes a URI and token instead and needs no
ATTACH, but then every statement repeats the token and there is no session to
read a catalog from.) This is why an ATTACH can never itself be wrapped: the
wrapper's first argument is what the ATTACH creates.

Cmd+Shift+T, the status bar badge, or `scripts/quackpad target <name|local>`
switches between them.

## A local Quack server to try it with

```python
import duckdb
con = duckdb.connect("srv.duckdb")
con.execute("LOAD quack")
con.execute("CALL quack_serve('quack:localhost', token = 'secret-token')")
input("serving on :9494, Enter to stop")
```
