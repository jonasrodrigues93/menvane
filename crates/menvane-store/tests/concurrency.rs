use menvane_core::{EventKind, TranscriptEvent};
use menvane_gateway::Vector;
use menvane_store::{Store, is_busy};
use rusqlite::{Connection, params};
use std::path::Path;
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

const JOBS: usize = 80;
const IMPORT_EVENTS: usize = 3_000;

fn event(key: String) -> TranscriptEvent {
    TranscriptEvent {
        source_key: key.clone(),
        agent: "test".into(),
        session_id: "concurrency".into(),
        parent_session_id: None,
        project_id: None,
        project_name: None,
        cwd: None,
        machine: "test".into(),
        occurred_at_ms: 1,
        kind: EventKind::UserInput,
        content: key,
        tool_call_id: None,
    }
}

fn open(db: &Path) -> rusqlite::Result<Store> {
    Store::open_with_busy_timeout(db, 100)
}

fn record<T>(result: rusqlite::Result<T>, errors: &Mutex<Vec<String>>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            let kind = if is_busy(&error) { "busy" } else { "other" };
            let code = match &error {
                rusqlite::Error::SqliteFailure(failure, _) => failure.extended_code.to_string(),
                _ => "none".into(),
            };
            errors.lock().unwrap().push(format!("{kind} code={code}: {error}"));
            None
        }
    }
}

#[test]
fn daemon_writers_share_one_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("events.db");
    let seed = open(&db).unwrap();
    for id in 0..JOBS {
        seed.connection()
            .execute(
                "INSERT INTO turns(id,agent,session_id,machine,started_at_ms,ended_at_ms,end_reason) VALUES(?1,'test',?1,'test',?2,?2,'session_end')",
                params![format!("job-{id}"), id as i64],
            )
            .unwrap();
        seed.connection()
            .execute(
                "INSERT INTO pipeline_jobs(turn_id,stage,origin,state,updated_at_ms) VALUES(?1,'index','live','ready',0)",
                [format!("job-{id}")],
            )
            .unwrap();
    }
    drop(seed);

    let errors = Arc::new(Mutex::new(Vec::new()));
    let capture_count = Arc::new(Mutex::new(0usize));
    let barrier = Arc::new(Barrier::new(13));
    let end = Instant::now() + Duration::from_secs(5);
    let mut handles = Vec::new();

    for worker in 0..8 {
        let (db, errors, barrier) = (db.clone(), errors.clone(), barrier.clone());
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            while Instant::now() < end {
                if let Some(mut store) = record(open(&db), &errors)
                    && let Some(job) = record(store.claim_job(1, 1, 1), &errors).flatten()
                {
                    let _ = record(
                        store.record_llm_call(
                            "test",
                            &job.turn_id,
                            1,
                            true,
                            None,
                            &serde_json::json!({"worker": worker}),
                        ),
                        &errors,
                    );
                    let vector =
                        Vector { model: "test".into(), prefix: "test".into(), dimension: 1, values: vec![1.0] };
                    let _ = record(store.save_vector(&job.turn_id, "document", &vector, "done"), &errors);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }));
    }
    for web in 0..2 {
        let (db, errors, barrier) = (db.clone(), errors.clone(), barrier.clone());
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let mut iteration = 0;
            while Instant::now() < end {
                if let Some(store) = record(open(&db), &errors) {
                    let _ = record(store.count(), &errors);
                    let _ = record(store.mark_session_index("web", &format!("{web}-{iteration}")), &errors);
                }
                iteration += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
        }));
    }
    {
        let (db, errors, barrier, capture_count) = (db.clone(), errors.clone(), barrier.clone(), capture_count.clone());
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let mut iteration = 0;
            while Instant::now() < end {
                if let Some(mut store) = record(open(&db), &errors)
                    && let Some(inserted) = record(store.append(&[event(format!("capture-{iteration}"))]), &errors)
                {
                    *capture_count.lock().unwrap() += inserted;
                }
                iteration += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
        }));
    }
    {
        let (db, errors, barrier) = (db.clone(), errors.clone(), barrier.clone());
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let events: Vec<_> = (0..IMPORT_EVENTS).map(|id| event(format!("import-{id}"))).collect();
            if let Some(mut store) = record(open(&db), &errors) {
                for chunk in events.chunks(500) {
                    let _ = record(store.append(chunk), &errors);
                }
            }
        }));
    }
    barrier.wait();
    for handle in handles {
        handle.join().unwrap();
    }

    let store = open(&db).unwrap();
    let errors = errors.lock().unwrap();
    let busy = errors.iter().filter(|error| error.starts_with("busy ")).count();
    let mut codes = std::collections::BTreeMap::new();
    for error in errors.iter() {
        *codes.entry(error.split(':').next().unwrap()).or_insert(0usize) += 1;
    }
    eprintln!("stress errors: total={}, busy={}, codes={codes:?}", errors.len(), busy);
    assert!(errors.is_empty(), "stress errors: total={}, busy={}, codes={codes:?}", errors.len(), busy);
    assert_eq!(store.count().unwrap(), (IMPORT_EVENTS + *capture_count.lock().unwrap()) as i64);
    let (done, vectors, calls, inconsistent): (i64, i64, i64, i64) = store.connection().query_row(
        "SELECT (SELECT count(*) FROM pipeline_jobs WHERE state='done'), (SELECT count(*) FROM episode_vectors), (SELECT count(*) FROM llm_calls WHERE stage='test'), (SELECT count(*) FROM pipeline_jobs WHERE state!='done' OR attempts!=0 OR infra_attempts!=0)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!((done, vectors, calls, inconsistent), (JOBS as i64, JOBS as i64, JOBS as i64, 0));
    let duplicate_calls: i64 = store.connection().query_row(
        "SELECT count(*) FROM (SELECT subject FROM llm_calls WHERE stage='test' GROUP BY subject HAVING count(*) != 1)",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(duplicate_calls, 0);
}

#[test]
fn waits_for_another_connection_to_commit() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("events.db");
    let mut store = Store::open_with_busy_timeout(&db, 1_000).unwrap();
    let lock = Connection::open(&db).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        lock.execute_batch("COMMIT").unwrap();
    });
    let started = Instant::now();
    let reopened = Store::open_with_busy_timeout(&db, 1_000).unwrap();
    assert!(started.elapsed() < Duration::from_millis(80), "opening an initialized store waited for the writer");
    assert_eq!(reopened.count().unwrap(), 0);
    assert_eq!(store.append(&[event("cross-process".into())]).unwrap(), 1);
    release.join().unwrap();
    assert!(started.elapsed() >= Duration::from_millis(80));
}
