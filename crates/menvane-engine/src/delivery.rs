use menvane_gateway::Vector;
use serde::{Deserialize, Serialize};

pub fn cosine(a: &Vector, b: &Vector) -> Option<f64> {
    if a.model != b.model || a.dimension != b.dimension || a.values.len() != b.values.len() || a.values.is_empty() {
        return None;
    }
    let (mut dot, mut x, mut y) = (0.0, 0.0, 0.0);
    for (&u, &v) in a.values.iter().zip(&b.values) {
        dot += f64::from(u) * f64::from(v);
        x += f64::from(u).powi(2);
        y += f64::from(v).powi(2);
    }
    (x > 0.0 && y > 0.0).then(|| dot / (x.sqrt() * y.sqrt()))
}

/// An episode as listed to the agent (session start, per prompt) or as a search result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EpisodeHit {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub date_ms: i64,
    /// Project name, when the episode has one.
    pub project: Option<String>,
    /// Host of the episode, when it differs from the current one (first 8 characters of its machine id).
    pub host: Option<String>,
    /// Cosine of the best section with the query.
    pub score: f64,
}

pub fn single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Host shown for an episode recorded on `machine`: the first 8 characters, only when it is not `current`.
pub fn host_label<'a>(machine: &'a str, current: &str) -> Option<&'a str> {
    if machine.is_empty() || machine == current {
        return None;
    }
    let end = machine.char_indices().nth(8).map_or(machine.len(), |(i, _)| i);
    Some(&machine[..end])
}

/// One episode entry: `[id] title (date · project · host)`, then the summary on one line. Missing parts are left out.
pub struct Entry<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub date_ms: i64,
    pub project: Option<&'a str>,
    pub host: Option<&'a str>,
    pub summary: &'a str,
    /// Cosine shown after the header (search results only).
    pub score: Option<f64>,
}

pub fn render_entry(entry: &Entry) -> String {
    let mut meta = vec![menvane_core::time::date_utc(entry.date_ms)];
    for part in [entry.project, entry.host].into_iter().flatten() {
        let part = single_line(part);
        if !part.is_empty() {
            meta.push(part);
        }
    }
    let mut line1 = format!("[{}] {} ({})", entry.id, single_line(entry.title), meta.join(" · "));
    if let Some(score) = entry.score {
        line1.push_str(&format!(" · {score:.2}"));
    }
    format!("{line1}\n{}", single_line(entry.summary))
}

pub fn render_episode_hits(hits: &[EpisodeHit]) -> String {
    hits.iter()
        .map(|h| {
            render_entry(&Entry {
                id: &h.id,
                title: &h.title,
                date_ms: h.date_ms,
                project: h.project.as_deref(),
                host: h.host.as_deref(),
                summary: &h.summary,
                score: Some(h.score),
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_collapses_whitespace() {
        assert_eq!(single_line("  foo \n bar \t baz  "), "foo bar baz");
    }

    fn entry<'a>(project: Option<&'a str>, host: Option<&'a str>, score: Option<f64>) -> Entry<'a> {
        Entry {
            id: "e-1",
            title: "My  Title",
            date_ms: 1_700_000_000_000,
            project,
            host,
            summary: "My\nsummary.",
            score,
        }
    }

    #[test]
    fn entry_rendering_shows_present_parts_only() {
        let date = menvane_core::time::date_utc(1_700_000_000_000);
        assert_eq!(render_entry(&entry(None, None, None)), format!("[e-1] My Title ({date})\nMy summary."));
        assert_eq!(
            render_entry(&entry(Some("owner/repo"), Some("abcdef12"), None)),
            format!("[e-1] My Title ({date} · owner/repo · abcdef12)\nMy summary.")
        );
        assert_eq!(
            render_entry(&entry(Some("  "), None, Some(0.834))),
            format!("[e-1] My Title ({date}) · 0.83\nMy summary.")
        );
    }

    #[test]
    fn host_label_is_the_first_eight_characters_and_only_for_other_hosts() {
        assert_eq!(host_label("abcdef0123456789", "abcdef0123456789"), None);
        assert_eq!(host_label("abcdef0123456789", "other"), Some("abcdef01"));
        assert_eq!(host_label("short", "other"), Some("short"));
        assert_eq!(host_label("", "other"), None);
        assert_eq!(host_label("ééééééééé", "other"), Some("éééééééé"));
    }
}
