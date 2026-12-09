use anyhow::{Result, bail};
use menvane_core::Episode;

/// Strips at most one wrapping code fence (``` or ```markdown at start, ``` at end).
fn strip_fence(text: &str) -> &str {
    let t = text.trim();
    let inner = t.strip_prefix("```markdown").or_else(|| t.strip_prefix("```")).and_then(|rest| {
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        rest.strip_suffix("```").map(|r| r.strip_suffix('\n').unwrap_or(r))
    });
    inner.unwrap_or(text)
}

/// Parses a front-matter reply into an Episode.
///
pub fn parse_episode(raw: &str) -> Result<Episode> {
    let text = strip_fence(raw).replace("\r\n", "\n");
    let text = text.trim_start();
    let Some(rest) = text.strip_prefix("---") else {
        bail!("frontmatter: reply does not start with ---");
    };
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    // Find the closing ---
    let Some(close) = rest.find("\n---") else {
        bail!("frontmatter: no closing --- found");
    };
    let header = &rest[..close];
    let body_start = close + 4; // skip \n---
    let body_rest = &rest[body_start..];
    let body = body_rest.strip_prefix('\n').unwrap_or(body_rest);

    // Parse exactly three keys in order.
    let lines: Vec<&str> = header.lines().collect();
    if lines.len() != 3 {
        bail!("frontmatter: expected exactly 3 keys, found {}", lines.len());
    }
    let parse_key = |line: &str, expected: &str| -> Result<String> {
        let Some(value) = line.strip_prefix(expected).map(|v| v.strip_prefix(' ').unwrap_or(v)) else {
            bail!("frontmatter: expected key {expected:?}, got {line:?}");
        };
        Ok(value.trim().to_string())
    };
    let title = parse_key(lines[0], "title:")?;
    if title.is_empty() {
        bail!("frontmatter: empty title");
    }
    let objective = parse_key(lines[1], "objective:")?;
    let summary = parse_key(lines[2], "summary:")?;

    Ok(Episode { title, objective, summary, body: body.to_string() })
}
