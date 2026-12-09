use menvane::{live, paths::Paths, settings, web};
use menvane_gateway::{Gateway, Task};
use serde_json::json;
use std::net::TcpListener;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::{Duration, Instant};

fn paths() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: dir.path().join("data"),
        config_dir: dir.path().join("config"),
        state_dir: dir.path().join("state"),
    };
    (dir, paths)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn answers(port: u16) -> bool {
    ureq::get(&format!("http://127.0.0.1:{port}/api/stages")).call().is_ok()
}

#[test]
fn ui_listener_follows_a_saved_port_change() {
    let (_dir, paths) = paths();
    let (first, second) = (free_port(), free_port());
    settings::save(&paths, &json!({"ui": {"port": first}})).ok().unwrap();
    let config = live::LiveConfig::new(&paths).unwrap();
    let server = web::start_live(paths.clone(), config, None, None, true).unwrap();
    assert_eq!(server.port(), first);
    assert!(answers(first));

    settings::save(&paths, &json!({"ui": {"port": second}})).ok().unwrap();
    wait_for("the new port to answer", || answers(second));
    assert_eq!(server.port(), second);
    assert!(!answers(first), "the old port must stop answering");
}

#[test]
fn applier_pushes_saved_endpoint_settings_into_the_running_gateway() {
    let (_dir, paths) = paths();
    let config = live::LiveConfig::new(&paths).unwrap();
    let loaded = config.current();
    let gateway = Arc::new(
        Gateway::new(
            loaded.config.embeddings.clone(),
            loaded.config.chat.clone(),
            loaded.config.embedding_prefixes.clone(),
        )
        .unwrap(),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let applier = live::spawn_applier(config, Some(gateway.clone()), None, stop.clone());
    let before = gateway.prefix(Task::SearchResult);

    settings::save(&paths, &json!({"embedding_prefixes": {"search_result": "pergunta: "}})).ok().unwrap();
    wait_for("the gateway to switch prefixes", || gateway.prefix(Task::SearchResult) == "pergunta: ");
    assert_ne!(before, "pergunta: ");

    settings::save(&paths, &json!({"embedding_prefixes": {"search_result": null}})).ok().unwrap();
    wait_for("the default prefix to return", || gateway.prefix(Task::SearchResult) == before);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    applier.join().unwrap();
}
