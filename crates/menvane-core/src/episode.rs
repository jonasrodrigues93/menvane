use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Episode {
    pub title: String,
    pub objective: String,
    pub summary: String,
    pub body: String,
}

/// A part of an episode body: the heading text (empty before the first heading) and the text under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub text: String,
}

impl Episode {
    /// Front-matter + body markdown, ready for embedding or display.
    pub fn render_markdown(&self) -> String {
        format!(
            "---\ntitle: {}\nobjective: {}\nsummary: {}\n---\n{}",
            self.title, self.objective, self.summary, self.body,
        )
    }

    /// Body sections, split at markdown headings (`#` to `######`) outside fenced code. Sections without
    /// text under them are left out.
    pub fn sections(&self) -> Vec<Section> {
        let mut sections = Vec::new();
        let mut heading = String::new();
        let mut lines: Vec<&str> = Vec::new();
        let mut fence: Option<&str> = None;
        for line in self.body.lines() {
            let trimmed = line.trim_start();
            match fence {
                Some(marker) if trimmed.starts_with(marker) => fence = None,
                Some(_) => {}
                None => {
                    if let Some(marker) = ["```", "~~~"].into_iter().find(|marker| trimmed.starts_with(marker)) {
                        fence = Some(marker);
                    } else if let Some(title) = heading_text(line) {
                        push_section(&mut sections, std::mem::replace(&mut heading, title), &mut lines);
                        continue;
                    }
                }
            }
            lines.push(line);
        }
        push_section(&mut sections, heading, &mut lines);
        sections
    }
}

/// The text of an ATX heading line (up to three spaces of indent, one to six `#`, then a space or the end).
fn heading_text(line: &str) -> Option<String> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return None;
    }
    let hashes = rest.chars().take_while(|c| *c == '#').count();
    let after = &rest[hashes..];
    if !(1..=6).contains(&hashes) || !(after.is_empty() || after.starts_with([' ', '\t'])) {
        return None;
    }
    Some(after.trim().to_string())
}

fn push_section(sections: &mut Vec<Section>, heading: String, lines: &mut Vec<&str>) {
    let text = lines.join("\n");
    let text = text.trim();
    if !text.is_empty() {
        sections.push(Section { heading, text: text.to_string() });
    }
    lines.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_requires_all_fields_and_rejects_removed_fields() {
        let json = serde_json::json!({"title":"t","objective":"x","summary":"y","body":"b"});
        assert!(serde_json::from_value::<Episode>(json.clone()).is_ok());
        let mut missing = json.clone();
        missing.as_object_mut().unwrap().remove("summary");
        assert!(serde_json::from_value::<Episode>(missing).is_err());
        let mut legacy = json;
        legacy["tags"] = serde_json::json!([]);
        assert!(serde_json::from_value::<Episode>(legacy).is_err());
    }

    fn sections_of(body: &str) -> Vec<(String, String)> {
        let episode = Episode { title: "t".into(), objective: "o".into(), summary: "s".into(), body: body.into() };
        episode.sections().into_iter().map(|section| (section.heading, section.text)).collect()
    }

    #[test]
    fn sections_split_at_headings_and_keep_text_before_the_first_heading() {
        let sections = sections_of("Intro line.\n\n## Setup\nInstall it.\n### Detail\nMore.\n# Last\nDone.\n");
        assert_eq!(
            sections,
            [
                ("".to_string(), "Intro line.".to_string()),
                ("Setup".to_string(), "Install it.".to_string()),
                ("Detail".to_string(), "More.".to_string()),
                ("Last".to_string(), "Done.".to_string()),
            ]
        );
    }

    #[test]
    fn sections_without_text_are_left_out() {
        assert_eq!(sections_of("## A\n\n## B\ntext"), [("B".to_string(), "text".to_string())]);
        assert!(sections_of("  \n\n## Only heading\n").is_empty());
    }

    #[test]
    fn hashes_inside_fenced_code_and_non_headings_are_text() {
        assert_eq!(
            sections_of("## Run\n```bash\n# comment\n```\nafter"),
            [("Run".to_string(), "```bash\n# comment\n```\nafter".to_string())]
        );
        assert_eq!(sections_of("#######seven\n#hashtag"), [("".to_string(), "#######seven\n#hashtag".to_string())]);
    }

    #[test]
    fn render_markdown_produces_frontmatter_and_body() {
        let episode = Episode {
            title: "Deploy NAS".into(),
            objective: "Set up NAS storage".into(),
            summary: "NAS deployed.".into(),
            body: "## Details\nPort 5000.".into(),
        };
        let md = episode.render_markdown();
        assert!(md.starts_with("---\n"));
        assert!(md.contains("title: Deploy NAS\n"));
        assert!(md.contains("summary: NAS deployed.\n"));
        assert!(!md.contains("tags:"));
        assert!(md.ends_with("## Details\nPort 5000."));
    }
}
