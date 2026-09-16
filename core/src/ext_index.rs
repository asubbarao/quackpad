//! Index of functions provided by extensions that may not be loaded in the
//! session, so autocomplete can offer them. Each extension is loaded in its
//! own throwaway DuckDB instance (the app runs these in child processes, so a
//! misbehaving third-party extension cannot take the editor down) and its
//! functions are whatever appeared after LOAD.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;

use duckdb::{Config, Connection};
use serde::{Deserialize, Serialize};

use crate::catalog::{read_functions, FunctionInfo};
use crate::source::Target;
use crate::engine::err_text;

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ExtIndex {
    pub duckdb_version: String,
    pub extensions: Vec<String>,
    pub functions: Vec<FunctionInfo>,
    pub failures: Vec<IndexFailure>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct IndexFailure {
    pub extension: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtRef {
    pub name: String,
    /// `None` for core extensions, `Some("community")` etc. otherwise.
    pub repo: Option<String>,
}

fn quiet_instance() -> Result<Connection, String> {
    let cfg = Config::default()
        .enable_autoload_extension(false)
        .and_then(|c| c.with("autoinstall_known_extensions", "false"))
        .map_err(err_text)?;
    Connection::open_in_memory_with_flags(cfg).map_err(err_text)
}

fn ident(name: &str) -> Result<&str, String> {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(name)
    } else {
        Err(format!("invalid extension name {name:?}"))
    }
}

pub fn duckdb_version() -> String {
    quiet_instance()
        .and_then(|c| {
            c.query_row("SELECT library_version FROM pragma_version()", [], |r| r.get::<_, String>(0))
                .map_err(err_text)
        })
        .unwrap_or_default()
}

pub fn index_one(ext: &ExtRef) -> Result<Vec<FunctionInfo>, String> {
    let name = ident(&ext.name)?;
    let conn = quiet_instance()?;
    let before: HashSet<String> = read_functions(&conn, &Target::Local)?.iter().map(FunctionInfo::signature_key).collect();
    let install = match &ext.repo {
        Some(repo) => format!("INSTALL {name} FROM {}", ident(repo)?),
        None => format!("INSTALL {name}"),
    };
    conn.execute_batch(&install).map_err(err_text)?;
    conn.execute_batch(&format!("LOAD {name}")).map_err(err_text)?;
    let mut added: Vec<FunctionInfo> = read_functions(&conn, &Target::Local)?
        .into_iter()
        .filter(|f| !before.contains(&f.signature_key()))
        .collect();
    for f in &mut added {
        f.extension = Some(ext.name.clone());
    }
    Ok(added)
}

/// Core extensions this DuckDB build knows about, minus the ones compiled in.
pub fn core_extensions() -> Result<Vec<ExtRef>, String> {
    let conn = quiet_instance()?;
    let mut stmt = conn
        .prepare("SELECT extension_name FROM duckdb_extensions() WHERE NOT loaded ORDER BY 1")
        .map_err(err_text)?;
    let names = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(err_text)?;
    names
        .map(|n| n.map(|name| ExtRef { name, repo: None }).map_err(err_text))
        .collect()
}

/// Community extensions already installed in the default extension directory.
pub fn installed_community_extensions() -> Result<Vec<ExtRef>, String> {
    let conn = quiet_instance()?;
    let mut stmt = conn
        .prepare(
            "SELECT extension_name FROM duckdb_extensions()
             WHERE installed AND installed_from = 'community' ORDER BY 1",
        )
        .map_err(err_text)?;
    let names = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(err_text)?;
    names
        .map(|n| n.map(|name| ExtRef { name, repo: Some("community".into()) }).map_err(err_text))
        .collect()
}

/// Every published community extension, read from the community-extensions
/// repository listing.
pub fn all_community_extensions() -> Result<Vec<ExtRef>, String> {
    let conn = quiet_instance()?;
    conn.execute_batch("INSTALL httpfs; LOAD httpfs;").map_err(err_text)?;
    let mut stmt = conn
        .prepare(
            "SELECT name FROM read_json_auto('https://api.github.com/repos/duckdb/community-extensions/contents/extensions')
             WHERE type = 'dir' ORDER BY 1",
        )
        .map_err(err_text)?;
    let names = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(err_text)?;
    names
        .map(|n| n.map(|name| ExtRef { name, repo: Some("community".into()) }).map_err(err_text))
        .collect()
}

/// Indexes `exts` using `run_one` (in-process in tests, a child process in the
/// app), `parallel` at a time. `progress` receives (done, total, name).
pub fn build_index<F, P>(exts: Vec<ExtRef>, parallel: usize, run_one: F, progress: P) -> ExtIndex
where
    F: Fn(&ExtRef) -> Result<Vec<FunctionInfo>, String> + Sync,
    P: Fn(usize, usize, &str) + Sync,
{
    let total = exts.len();
    let queue = Mutex::new(exts.into_iter().collect::<VecDeque<_>>());
    let results = Mutex::new(Vec::new());
    let done = Mutex::new(0usize);
    std::thread::scope(|s| {
        for _ in 0..parallel.max(1) {
            s.spawn(|| loop {
                let Some(ext) = queue.lock().unwrap().pop_front() else { break };
                let r = run_one(&ext);
                let n = {
                    let mut d = done.lock().unwrap();
                    *d += 1;
                    *d
                };
                progress(n, total, &ext.name);
                results.lock().unwrap().push((ext, r));
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    let mut index = ExtIndex { duckdb_version: duckdb_version(), ..Default::default() };
    for (ext, r) in results {
        match r {
            Ok(funcs) => {
                index.extensions.push(ext.name);
                index.functions.extend(funcs);
            }
            Err(error) => index.failures.push(IndexFailure { extension: ext.name, error }),
        }
    }
    index
}

/// Entry point for the `--index-extension <name> [repo]` child mode. Prints a
/// JSON array of functions on success; exit code 1 and the error on stderr
/// otherwise.
pub fn child_main(args: &[String]) -> i32 {
    let Some(name) = args.first() else {
        eprintln!("usage: --index-extension <name> [repo]");
        return 2;
    };
    let ext = ExtRef { name: name.clone(), repo: args.get(1).cloned() };
    match index_one(&ext) {
        Ok(funcs) => {
            println!("{}", serde_json::to_string(&funcs).unwrap_or_else(|_| "[]".into()));
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_names() {
        assert!(index_one(&ExtRef { name: "x; drop".into(), repo: None }).is_err());
        assert!(index_one(&ExtRef { name: "h3".into(), repo: Some("community; x".into()) }).is_err());
    }

    #[test]
    fn lists_core_extensions() {
        let core = core_extensions().unwrap();
        assert!(core.iter().any(|e| e.name == "spatial"), "{core:?}");
        assert!(core.iter().all(|e| e.repo.is_none()));
    }

    #[test]
    fn build_index_collects_results_and_failures() {
        let exts = vec![
            ExtRef { name: "good".into(), repo: None },
            ExtRef { name: "bad".into(), repo: None },
        ];
        let calls = Mutex::new(0);
        let idx = build_index(
            exts,
            2,
            |e| {
                if e.name == "bad" {
                    return Err("boom".into());
                }
                Ok(vec![FunctionInfo {
                    name: "good_fn".into(),
                    kind: "scalar".into(),
                    params: vec!["a".into()],
                    param_types: vec!["INTEGER".into()],
                    return_type: Some("INTEGER".into()),
                    varargs: None,
                    description: None,
                    examples: vec![],
                    database: None,
                    schema: None,
                    extension: Some(e.name.clone()),
                }])
            },
            |_, _, _| *calls.lock().unwrap() += 1,
        );
        assert_eq!(*calls.lock().unwrap(), 2);
        assert_eq!(idx.extensions, ["good"]);
        assert_eq!(idx.functions[0].name, "good_fn");
        assert_eq!(idx.failures[0].extension, "bad");
        assert!(idx.duckdb_version.starts_with("v1.5"));
    }
}
