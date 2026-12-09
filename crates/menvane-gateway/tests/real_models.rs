use menvane_gateway::{Gateway, ModelConfig, Prefixes, Priority, Task};
use serde::Deserialize;

#[test]
fn real_embedding_prefixes() {
    if std::env::var("MENVANE_TEST_REAL_MODELS").as_deref() != Ok("1") {
        return;
    }
    let embeddings = ModelConfig {
        base_url: std::env::var("MENVANE_TEST_EMBEDDINGS_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
        model: std::env::var("MENVANE_TEST_EMBEDDINGS_MODEL").unwrap_or_else(|_| "embeddinggemma-2".into()),
        ..ModelConfig::default()
    };
    let gateway = Gateway::new(embeddings, ModelConfig::default(), Prefixes::default()).unwrap();
    let vector = gateway.embed(Task::SearchResult, "teste", Priority::Pipeline).unwrap();
    assert!(!vector.values.is_empty());
    assert_eq!(vector.dimension, 768);
    assert_eq!(vector.dimension, vector.values.len());
    let document = gateway.embed_document("teste", "documento", Priority::Pipeline).unwrap();
    assert!(!document.values.is_empty());
}

#[test]
fn real_structured_chat() {
    if std::env::var("MENVANE_TEST_REAL_CHAT").as_deref() != Ok("1") {
        return;
    }
    let chat = ModelConfig {
        base_url: std::env::var("MENVANE_TEST_CHAT_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
        model: std::env::var("MENVANE_TEST_CHAT_MODEL").unwrap_or_else(|_| "gemma-4-26b-no-reasoning".into()),
        ..ModelConfig::default()
    };
    let gateway = Gateway::new(ModelConfig::default(), chat, Prefixes::default()).unwrap();
    #[derive(Deserialize)]
    struct Reply {
        ok: bool,
    }
    let reply: Reply = gateway.chat_json("Reply with JSON only: ok=true.", "test", Priority::Pipeline).unwrap();
    assert!(reply.ok);
}
