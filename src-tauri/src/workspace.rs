//! One persistent DuckDB instance, one connection per session group, bounded execution.
use std::{collections::HashMap, path::Path, sync::{Arc, Condvar, Mutex}};
use duckdb::{Connection, Config};
use quackpad_core::engine::{Engine, InterruptHandleRef, RunResponse};
use crate::{resolve_target, refused};

pub struct PadSession {
    pub engine: Mutex<Engine>,
    pub running: Mutex<Option<String>>,
    interrupt: InterruptHandleRef,
}

pub struct Workspace {
    root: Mutex<Connection>,
    sessions: Mutex<HashMap<String, Arc<PadSession>>>,
    active: Mutex<usize>,
    ready: Condvar,
    parallelism: usize,
}

struct Permit<'a>(&'a Workspace);
impl Drop for Permit<'_> {
    fn drop(&mut self) { *self.0.active.lock().unwrap() -= 1; self.0.ready.notify_one(); }
}

impl Workspace {
    pub fn open(path: &Path, config: Config, parallelism: usize) -> Result<Self,String> {
        let root=Connection::open_with_flags(path,config).map_err(|e|e.to_string())?;
        Ok(Self{root:Mutex::new(root),sessions:Mutex::new(HashMap::new()),active:Mutex::new(0),ready:Condvar::new(),parallelism:parallelism.max(1)})
    }
    pub fn connection(&self) -> Result<Connection,String> {
        self.root.lock().unwrap().try_clone().map_err(|e|e.to_string())
    }
    pub fn session(&self, group: &str) -> Result<Arc<PadSession>,String> {
        let mut sessions=self.sessions.lock().unwrap();
        if let Some(session)=sessions.get(group) { return Ok(session.clone()); }
        let engine=Engine::from_connection(self.connection()?);
        let session=Arc::new(PadSession{interrupt:InterruptHandleRef(engine.interrupt_handle()),engine:Mutex::new(engine),running:Mutex::new(None)});
        sessions.insert(group.into(),session.clone());
        Ok(session)
    }
    fn permit(&self) -> Permit<'_> {
        let mut active=self.active.lock().unwrap();
        while *active>=self.parallelism { active=self.ready.wait(active).unwrap(); }
        *active+=1;
        Permit(self)
    }
    pub fn run(&self, group: &str, id: &str, sql: &str, target: &str, cwd: Option<&str>, limit: usize, cancelled: impl Fn() -> bool) -> Result<RunResponse,String> {
        let session=self.session(group)?;
        let mut engine=session.engine.lock().unwrap();
        let _permit=self.permit();
        let target=match resolve_target(&engine,target) { Ok(t)=>t,Err(e)=>return Ok(refused(&engine,e)) };
        engine.set_target(target);
        if let Some(cwd)=cwd {
            engine.connection().execute_batch(&format!("SET file_search_path = {}", quackpad_core::source::sql_string(cwd))).map_err(|e|e.to_string())?;
        }
        // Publish identity before the final cancellation check; an interrupt
        // racing this boundary either flags the request or stops this exact run.
        *session.running.lock().unwrap()=Some(id.into());
        let response=if cancelled() {
            let mut response=refused(&engine,"Cancelled before execution".into());
            response.interrupted=true; response
        } else { engine.run(sql,limit) };
        *session.running.lock().unwrap()=None;
        Ok(response)
    }
    pub fn cancel(&self,id:&str)->bool {
        for session in self.sessions.lock().unwrap().values() {
            let running=session.running.lock().unwrap();
            if running.as_deref()==Some(id) {session.interrupt.interrupt();return true;}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;
    #[test]
    fn many_pads_share_storage_and_budget_but_not_temporary_state() {
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("workspace.duckdb");
        {
            let w=Workspace::open(&path,Config::default().max_memory("4GiB").unwrap(),2).unwrap();
            for n in 0..25 {
                let r=w.run(&n.to_string(),"run","CREATE TEMP TABLE same AS SELECT 42 n; SELECT n FROM same","local",None,10,||false).unwrap();
                assert!(r.error.is_none(),"{:?}",r.error);
            }
            let r=w.run("0","again","SELECT n FROM same","local",None,10,||false).unwrap();
            assert!(r.error.is_none());
            assert!(w.run("0","save","CREATE TABLE durable AS SELECT 99 n","local",None,10,||false).unwrap().error.is_none());
            assert!(w.run("24","see","SELECT n FROM durable","local",None,10,||false).unwrap().error.is_none());
            assert_eq!(w.connection().unwrap().query_row("SELECT current_setting('memory_limit')",[],|r|r.get::<_,String>(0)).unwrap(),"4.0 GiB");
        }
        let w=Workspace::open(&path,Config::default(),2).unwrap();
        assert!(w.run("0","restore","SELECT n FROM durable","local",None,10,||false).unwrap().error.is_none());
        assert!(w.run("0","lost","SELECT n FROM same","local",None,10,||false).unwrap().error.is_some());
    }

    #[test]
    fn attachments_are_workspace_wide_across_pad_connections() {
        let dir=tempfile::tempdir().unwrap();
        let attached=dir.path().join("attached.duckdb");
        Connection::open(&attached).unwrap().execute_batch("CREATE TABLE answer AS SELECT 42 n").unwrap();
        let w=Workspace::open(&dir.path().join("workspace.duckdb"),Config::default(),2).unwrap();
        let first=w.session("first").unwrap();
        first.engine.lock().unwrap().connection().execute_batch(&format!("ATTACH {} AS shared",quackpad_core::source::sql_string(&attached.to_string_lossy()))).unwrap();
        let response=w.run("second","read","SELECT n FROM shared.main.answer","local",None,10,||false).unwrap();
        assert!(response.error.is_none(),"{:?}",response.error);
        assert_eq!(response.result.unwrap().rows[0][0].as_deref(),Some("42"));
    }

    #[test]
    fn quack_attachment_works_from_the_persistent_workspace() {
        let dir=tempfile::tempdir().unwrap();
        let server=Engine::open_file(&dir.path().join("server.duckdb")).unwrap();
        if server.connection().execute_batch("LOAD quack").is_err() {
            eprintln!("quack extension not installed; skipping");
            return;
        }
        let setup=server.run(
            "CREATE TABLE answer AS SELECT 42 n; CALL quack_serve('quack:localhost:19497', token='workspace-test')",
            10,
        );
        assert!(setup.error.is_none(),"{:?}",setup.error);
        let workspace=Workspace::open(&dir.path().join("workspace.duckdb"),Config::default(),2).unwrap();
        let session=workspace.session("startup").unwrap();
        let report=session.engine.lock().unwrap().run(
            "LOAD quack; CREATE SECRET quack_workspace_test (TYPE quack, TOKEN 'workspace-test', SCOPE 'quack:localhost:19497'); ATTACH 'quack:localhost:19497' AS dev (TYPE quack)",
            10,
        );
        assert!(report.error.is_none(),"{:?}",report.error);
        let result=workspace.run("pad","read","SELECT n FROM answer","dev",None,10,||false).unwrap();
        assert!(result.error.is_none(),"{:?}",result.error);
        assert_eq!(result.result.unwrap().rows[0][0].as_deref(),Some("42"));
        server.run("FROM quack_stop('quack:localhost:19497')",10);
    }

    #[test]
    #[ignore = "requires an explicitly selected external Quack server and token"]
    fn selected_external_quack_restores_as_a_workspace_target() {
        let token=std::env::var("QUACKPAD_TEST_QUACK_TOKEN").expect("QUACKPAD_TEST_QUACK_TOKEN");
        let dsn=std::env::var("QUACKPAD_TEST_QUACK_DSN").expect("QUACKPAD_TEST_QUACK_DSN");
        let name=std::env::var("QUACKPAD_TEST_QUACK_NAME").unwrap_or_else(|_|"dev".into());
        let dir=tempfile::tempdir().unwrap();
        let workspace=Workspace::open(&dir.path().join("workspace.duckdb"),Config::default(),2).unwrap();
        let session=workspace.session("startup").unwrap();
        let spec=quackpad_core::connect::ConnectSpec {
            name:name.clone(), kind:"quack".into(), dsn, token:Some(token), read_only:false,
        };
        let sql=quackpad_core::connect::connect_sql(&spec).unwrap().join(";\n");
        let report=session.engine.lock().unwrap().run(&sql,10);
        assert!(report.error.is_none(),"{:?}",report.error);
        let result=workspace.run("pad","read","SELECT 42 AS answer",&name,None,10,||false).unwrap();
        assert!(result.error.is_none(),"{:?}",result.error);
        assert_eq!(result.result.unwrap().rows[0][0].as_deref(),Some("42"));
    }

    #[test]
    fn two_pads_receive_execution_permits_concurrently() {
        let dir=tempfile::tempdir().unwrap();
        let workspace=Arc::new(Workspace::open(&dir.path().join("workspace.duckdb"),Config::default(),2).unwrap());
        let (entered_tx,entered_rx)=mpsc::channel();
        let (release_tx,release_rx)=mpsc::channel();
        let release=Arc::new(Mutex::new(release_rx));
        let mut threads=Vec::new();
        for _ in 0..2 {
            let workspace=workspace.clone();let entered=entered_tx.clone();let release=release.clone();
            threads.push(std::thread::spawn(move||{
                let _permit=workspace.permit(); entered.send(()).unwrap(); release.lock().unwrap().recv().unwrap();
            }));
        }
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        entered_rx.recv_timeout(Duration::from_secs(1)).expect("second pad was serialized behind the first");
        release_tx.send(()).unwrap();release_tx.send(()).unwrap();
        for thread in threads {thread.join().unwrap();}
    }
}
