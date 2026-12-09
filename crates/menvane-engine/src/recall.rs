//! Episode recall, shared by per-prompt injection and search.
//!
//! Two ranked lists over the episodes: the best cosine of the query with an episode's objective or section
//! vectors, and BM25 over its text. Reciprocal rank fusion combines the lists by position, so the scales of the
//! two signals never meet. Episodes of the same project and of the same host get a small boost on top.

use crate::delivery::cosine;
use menvane_gateway::Vector;
use menvane_store::{RecallEpisode, Store};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Column weights of the full-text index: id (never matched), title, objective, summary, body.
const BM25_WEIGHTS: [f64; 5] = [0.0, 3.0, 2.0, 2.0, 1.0];

/// Words that carry no meaning in a query, in Portuguese and English. Compared after folding case and accents.
const STOPWORDS: &[&str] = &[
    "a", "o", "as", "os", "um", "uma", "uns", "umas", "de", "do", "da", "dos", "das", "em", "no", "na", "nos", "nas",
    "por", "para", "pra", "pro", "com", "sem", "sobre", "entre", "e", "ou", "mas", "que", "se", "nao", "não", "sim",
    "ja", "já", "mais", "menos", "muito", "pouco", "isso", "isto", "esse", "essa", "este", "esta", "aquele", "aquela",
    "aqui", "ali", "la", "lá", "eu", "tu", "voce", "você", "ele", "ela", "nós", "vos", "eles", "elas", "me", "te",
    "lhe", "meu", "minha", "seu", "sua", "teu", "tua", "nosso", "nossa", "ao", "aos", "à", "às", "foi", "ser", "ter",
    "tem", "tinha", "está", "estao", "estão", "vai", "vou", "faz", "fazer", "pode", "podemos", "posso", "quero",
    "queria", "deve", "como", "quando", "onde", "qual", "quais", "porque", "porquê", "pq", "tbm", "tambem", "também",
    "agora", "entao", "então", "ainda", "so", "só", "bem", "tudo", "todo", "toda", "the", "an", "of", "to", "in", "on",
    "for", "with", "without", "and", "or", "but", "is", "are", "was", "were", "be", "been", "it", "this", "that",
    "these", "those", "i", "you", "we", "they", "he", "she", "my", "your", "our", "their", "us", "them", "does", "did",
    "can", "could", "should", "would", "will", "just", "not", "yes", "if", "then", "than", "at", "by", "from", "into",
    "about", "what", "which", "who", "how", "why", "when", "where", "all", "any", "some", "there", "here",
];

/// Query terms sent to BM25, at most this many.
const MAX_TERMS: usize = 64;

/// Settings of a recall, from the `recall` and `delivery` configuration.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// Top episodes taken from each list.
    pub candidates: usize,
    pub rrf_k: usize,
    pub project_boost: f64,
    pub host_boost: f64,
}

/// What a recall is for. Session, time, project and host are optional: search passes none of them.
#[derive(Clone, Copy, Debug)]
pub struct Query<'a> {
    /// The text of the query (already truncated); BM25 and the embedding both use it.
    pub text: &'a str,
    /// The embedding of `text`.
    pub vector: &'a Vector,
    /// The prompt's own session: its episodes are never candidates.
    pub session: Option<(&'a str, &'a str)>,
    /// Only episodes that started before this time (ms) are candidates.
    pub before_ms: Option<i64>,
    /// Project key of the prompt. Only path-free keys (`git:`, `gitdir:`, `marker:`) earn the boost.
    pub project: Option<&'a str>,
    /// Machine id of the prompt.
    pub host: Option<&'a str>,
}

/// The numbers behind a candidate's score.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Components {
    /// Best cosine over the episode's objective and section vectors (0 without vectors).
    pub best_cosine: f64,
    /// BM25 score (0 without a text match).
    pub bm25: f64,
    /// 1-based position in the BM25 list, when it is within the candidates.
    pub bm25_rank: Option<usize>,
    /// 1-based position in the vector list, when it is within the candidates.
    pub vector_rank: Option<usize>,
    /// Sum of `1 / (rrf_k + rank)` over the lists where the episode ranks within the candidates.
    pub rrf: f64,
    pub project_boost: f64,
    pub host_boost: f64,
    /// `rrf + project_boost + host_boost`.
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub episode: RecallEpisode,
    pub components: Components,
}

/// The query text recall works on: the first `max_chars` characters of the prompt.
pub fn query_text(prompt: &str, max_chars: usize) -> String {
    prompt.chars().take(max_chars).collect()
}

/// Lowercases and removes the accents of Latin letters, so that `Não` and `nao` compare equal.
fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ý' | 'ÿ' => 'y',
            other => other,
        })
        .collect()
}

/// Full-text query for the prompt: its distinct words of two or more characters, minus stopwords, joined by `OR`.
/// Each word is a quoted phrase, so punctuation cannot break the query. `None` when no word is left.
pub fn fts_query(text: &str) -> Option<String> {
    let folded = fold(text);
    let mut terms: Vec<String> = Vec::new();
    for token in folded.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if token.chars().count() < 2 || STOPWORDS.contains(&token) {
            continue;
        }
        // The tokenizer splits on underscores too, so `my_var` is the phrase `my var`.
        let term = token.replace('_', " ");
        if !term.chars().any(char::is_alphanumeric) || terms.contains(&term) {
            continue;
        }
        terms.push(term);
        if terms.len() == MAX_TERMS {
            break;
        }
    }
    (!terms.is_empty()).then(|| terms.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(" OR "))
}

/// Recall over the episodes of `store`, every candidate with its components, best first.
pub fn recall(store: &Store, query: &Query, params: &Params) -> anyhow::Result<Vec<Candidate>> {
    let episodes: Vec<RecallEpisode> =
        store.recall_episodes()?.into_iter().filter(|episode| eligible(episode, query)).collect();
    let ids: HashSet<&str> = episodes.iter().map(|episode| episode.id.as_str()).collect();

    let mut cosines: HashMap<String, f64> = HashMap::new();
    for (id, vector) in store.index_vectors()? {
        if !ids.contains(id.as_str()) {
            continue;
        }
        if let Some(cos) = cosine(query.vector, &vector) {
            let best = cosines.entry(id).or_insert(f64::NEG_INFINITY);
            *best = best.max(cos);
        }
    }

    let mut bm25: HashMap<String, f64> = HashMap::new();
    if let Some(matching) = fts_query(query.text) {
        for (id, score) in store.full_text_scores(&matching, BM25_WEIGHTS)? {
            if ids.contains(id.as_str()) {
                bm25.insert(id, score);
            }
        }
    }
    Ok(fuse(&episodes, &cosines, &bm25, query, params))
}

fn eligible(episode: &RecallEpisode, query: &Query) -> bool {
    let own_session =
        query.session.is_some_and(|(agent, session)| agent == episode.agent && session == episode.session_id);
    !own_session && query.before_ms.is_none_or(|before| episode.started_at_ms < before)
}

/// Keys that name a project by its repository or marker; path keys never earn the boost.
fn shared_project(key: &str) -> bool {
    ["git:", "gitdir:", "marker:"].iter().any(|prefix| key.starts_with(prefix))
}

/// Orders `scores` best first, ties by id.
fn ranked(scores: &HashMap<String, f64>) -> Vec<(&str, f64)> {
    let mut order: Vec<(&str, f64)> = scores.iter().map(|(id, score)| (id.as_str(), *score)).collect();
    order.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    order
}

/// Fuses the two lists of `episodes` (already eligible) into candidates, best first.
fn fuse(
    episodes: &[RecallEpisode],
    cosines: &HashMap<String, f64>,
    bm25: &HashMap<String, f64>,
    query: &Query,
    params: &Params,
) -> Vec<Candidate> {
    let vector_order = ranked(cosines);
    let text_order = ranked(bm25);
    let vector_rank: HashMap<&str, usize> = vector_order.iter().enumerate().map(|(i, (id, _))| (*id, i + 1)).collect();
    let text_rank: HashMap<&str, usize> = text_order.iter().enumerate().map(|(i, (id, _))| (*id, i + 1)).collect();
    let by_id: HashMap<&str, &RecallEpisode> = episodes.iter().map(|e| (e.id.as_str(), e)).collect();

    let within = |order: &[(&str, f64)]| -> BTreeSet<String> {
        order.iter().take(params.candidates).map(|(id, _)| id.to_string()).collect()
    };
    let mut ids = within(&vector_order);
    ids.extend(within(&text_order));

    let mut candidates: Vec<Candidate> = ids
        .iter()
        .filter_map(|id| {
            let episode = *by_id.get(id.as_str())?;
            let id = id.as_str();
            let vector_rank = vector_rank.get(id).copied().filter(|rank| *rank <= params.candidates);
            let bm25_rank = text_rank.get(id).copied().filter(|rank| *rank <= params.candidates);
            let rrf: f64 =
                [vector_rank, bm25_rank].into_iter().flatten().map(|rank| 1.0 / (params.rrf_k + rank) as f64).sum();
            let same_project =
                episode.project_id.as_deref().is_some_and(|key| shared_project(key) && query.project == Some(key));
            let project_boost = if same_project { params.project_boost } else { 0.0 };
            let host_boost = if query.host == Some(episode.machine.as_str()) { params.host_boost } else { 0.0 };
            let components = Components {
                best_cosine: cosines.get(id).copied().unwrap_or(0.0),
                bm25: bm25.get(id).copied().unwrap_or(0.0),
                bm25_rank,
                vector_rank,
                rrf,
                project_boost,
                host_boost,
                score: rrf + project_boost + host_boost,
            };
            Some(Candidate { episode: episode.clone(), components })
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.components.score.total_cmp(&a.components.score).then_with(|| a.episode.id.cmp(&b.episode.id))
    });
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(id: &str, project: Option<&str>, machine: &str) -> RecallEpisode {
        RecallEpisode {
            id: id.into(),
            agent: "codex".into(),
            session_id: "s".into(),
            started_at_ms: 0,
            project_id: project.map(Into::into),
            project_name: None,
            machine: machine.into(),
            title: String::new(),
            summary: String::new(),
        }
    }

    fn scores(pairs: &[(&str, f64)]) -> HashMap<String, f64> {
        pairs.iter().map(|(id, score)| (id.to_string(), *score)).collect()
    }

    fn vector() -> Vector {
        Vector { values: vec![1.0], model: "m".into(), prefix: String::new(), dimension: 1 }
    }

    fn params() -> Params {
        Params { candidates: 50, rrf_k: 60, project_boost: 0.01, host_boost: 0.01 }
    }

    #[test]
    fn fts_query_keeps_distinct_content_words_and_quotes_them() {
        assert_eq!(
            fts_query("Qual a porta de /etc/nginx/nginx.conf, __ ok? porta"),
            Some("\"porta\" OR \"etc\" OR \"nginx\" OR \"conf\" OR \"ok\"".to_string())
        );
        assert_eq!(fts_query("my_var"), Some("\"my var\"".to_string()));
        assert_eq!(fts_query("Não está, o que é"), None);
        assert_eq!(fts_query("ação"), Some("\"acao\"".to_string()));
        assert_eq!(fts_query("   "), None);
    }

    #[test]
    fn fts_query_is_capped_at_sixty_four_terms() {
        let text: String = (0..100).map(|i| format!("word{i} ")).collect();
        assert_eq!(fts_query(&text).unwrap().matches(" OR ").count(), 63);
    }

    #[test]
    fn query_text_truncates_by_characters() {
        assert_eq!(query_text("ação longa", 4), "ação");
        assert_eq!(query_text("curto", 100), "curto");
    }

    #[test]
    fn same_project_breaks_a_tie_and_other_projects_do_not() {
        let episodes = [episode("a", Some("git:other"), "m"), episode("b", Some("git:mine"), "m")];
        let cosines = scores(&[("a", 0.5), ("b", 0.5)]);
        // `b` ranks first in the text list, so both episodes have the same reciprocal rank sum.
        let bm25 = scores(&[("a", 1.0), ("b", 2.0)]);
        let v = vector();
        let mut query =
            Query { text: "x", vector: &v, session: None, before_ms: None, project: Some("git:mine"), host: None };
        let boosted = fuse(&episodes, &cosines, &bm25, &query, &params());
        assert_eq!(boosted[0].episode.id, "b");

        query.project = None;
        let plain = fuse(&episodes, &cosines, &bm25, &query, &params());
        assert_eq!(plain[0].episode.id, "a");
        assert_eq!(plain[0].components.score, plain[1].components.score);
    }

    #[test]
    fn path_keys_never_earn_the_project_boost() {
        let episodes = [episode("a", Some("cwd:m:/x"), "m"), episode("b", Some("legacy:/x"), "m")];
        let cosines = scores(&[("a", 0.5), ("b", 0.5)]);
        let v = vector();
        for key in ["cwd:m:/x", "legacy:/x"] {
            let query = Query { text: "", vector: &v, session: None, before_ms: None, project: Some(key), host: None };
            let found = fuse(&episodes, &cosines, &HashMap::new(), &query, &params());
            assert!(found.iter().all(|c| c.components.project_boost == 0.0), "{key}");
        }
    }

    #[test]
    fn lists_contribute_only_within_the_candidate_depth() {
        let episodes: Vec<RecallEpisode> = (0..3).map(|i| episode(&format!("e{i}"), None, "m")).collect();
        let cosines = scores(&[("e0", 0.9), ("e1", 0.8), ("e2", 0.7)]);
        let v = vector();
        let query = Query { text: "", vector: &v, session: None, before_ms: None, project: None, host: None };
        let params = Params { candidates: 2, ..params() };
        let found = fuse(&episodes, &cosines, &HashMap::new(), &query, &params);
        assert_eq!(found.iter().map(|c| c.episode.id.as_str()).collect::<Vec<_>>(), ["e0", "e1"]);
        assert_eq!(found[0].components.vector_rank, Some(1));
        assert!((found[1].components.rrf - 1.0 / 62.0).abs() < 1e-12);
    }
}
