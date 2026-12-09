use menvane_core::{EventKind, TranscriptEvent, Turn, TurnEnd};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Segments turns using only event log data and the config threshold.
/// Entry order breaks ties for events with identical timestamps (append-only order).
///
/// Turn boundaries come only from the root session's own events. Events of subagent sessions belong
/// to the turn that was current when the subagent STARTED (its first event), even when they are
/// recorded after a later root input, because a background subagent keeps working while the user
/// types new requests. Events before the first root user input have no request to belong to and
/// stay unsegmented.
pub fn segment(events: &[TranscriptEvent], inactivity_ms: i64) -> Vec<Turn> {
    assert!(inactivity_ms > 0);
    let parents: HashMap<(&str, &str), &str> = events
        .iter()
        .filter_map(|event| {
            event.parent_session_id.as_deref().map(|parent| ((event.agent.as_str(), event.session_id.as_str()), parent))
        })
        .collect();
    // Walks parent links; returns the root session and the ancestor directly below it (if any).
    let lineage = |event: &TranscriptEvent| {
        let mut session = event.session_id.as_str();
        let mut below_root = None;
        let mut seen = HashSet::new();
        while seen.insert(session) {
            match parents.get(&(event.agent.as_str(), session)) {
                Some(parent) => {
                    below_root = Some(session);
                    session = parent;
                }
                None => break,
            }
        }
        (session.to_string(), below_root.map(str::to_string))
    };
    type Item<'a> = (usize, &'a TranscriptEvent, Option<String>);
    let mut groups: BTreeMap<(String, String), Vec<Item>> = BTreeMap::new();
    for (seq, event) in events.iter().enumerate() {
        let (root, below_root) = lineage(event);
        let below_root = if event.session_id == root { None } else { below_root };
        groups.entry((event.agent.clone(), root)).or_default().push((seq, event, below_root));
    }
    let mut turns = Vec::new();
    for ((agent, session_id), mut group) in groups {
        group.sort_by_key(|(seq, event, _)| (event.occurred_at_ms, *seq));
        // Start of each subagent branch: its earliest event.
        let mut started: HashMap<&str, i64> = HashMap::new();
        for (_, event, below_root) in &group {
            if let Some(branch) = below_root {
                started.entry(branch.as_str()).or_insert(event.occurred_at_ms);
            }
        }
        let mut group_turns: Vec<(Turn, Vec<(i64, usize, String)>)> = Vec::new();
        let mut current: Option<Turn> = None;
        let mut entries: Vec<(i64, usize, String)> = Vec::new();
        let mut last_at = 0;
        let mut ended = false;
        for (seq, event, below_root) in &group {
            if below_root.is_some() {
                continue;
            }
            let is_root_input = event.kind == EventKind::UserInput;
            if is_root_input {
                if let Some(mut previous) = current.take() {
                    previous.end = if ended {
                        TurnEnd::SessionEnd
                    } else if event.occurred_at_ms.saturating_sub(last_at) >= inactivity_ms {
                        TurnEnd::Inactivity
                    } else {
                        TurnEnd::NextInput
                    };
                    previous.ended_at_ms = if previous.end == TurnEnd::Inactivity {
                        last_at.saturating_add(inactivity_ms)
                    } else {
                        last_at
                    };
                    group_turns.push((previous, std::mem::take(&mut entries)));
                }
                current = Some(Turn {
                    id: event.source_key.clone(),
                    agent: agent.clone(),
                    session_id: session_id.clone(),
                    project_id: event.project_id.clone(),
                    project_name: event.project_name.clone(),
                    machine: event.machine.clone(),
                    started_at_ms: event.occurred_at_ms,
                    ended_at_ms: event.occurred_at_ms,
                    end: TurnEnd::Inactivity,
                    event_source_keys: Vec::new(),
                });
                ended = false;
            }
            if let Some(turn) = current.as_mut() {
                if turn.project_id.is_none() {
                    turn.project_id = event.project_id.clone();
                    turn.project_name = event.project_name.clone();
                }
                entries.push((event.occurred_at_ms, *seq, event.source_key.clone()));
                last_at = event.occurred_at_ms;
                if event.kind == EventKind::SessionEnd {
                    ended = true;
                }
            }
        }
        if let Some(mut turn) = current {
            turn.end = if ended { TurnEnd::SessionEnd } else { TurnEnd::Inactivity };
            turn.ended_at_ms = if ended { last_at } else { last_at.saturating_add(inactivity_ms) };
            group_turns.push((turn, entries));
        }
        for (seq, event, below_root) in &group {
            let Some(branch) = below_root else { continue };
            let start = started[branch.as_str()];
            let owner = group_turns.iter().rposition(|(turn, _)| turn.started_at_ms <= start);
            if let Some(owner) = owner {
                let (turn, entries) = &mut group_turns[owner];
                if turn.project_id.is_none() {
                    turn.project_id = event.project_id.clone();
                    turn.project_name = event.project_name.clone();
                }
                turn.ended_at_ms = turn.ended_at_ms.max(event.occurred_at_ms);
                entries.push((event.occurred_at_ms, *seq, event.source_key.clone()));
            }
        }
        for (mut turn, mut entries) in group_turns {
            entries.sort_by_key(|(at, seq, _)| (*at, *seq));
            turn.event_source_keys = entries.into_iter().map(|(_, _, key)| key).collect();
            turns.push(turn);
        }
    }
    // The canonical id is a short hash of the source key of the turn's first user input (kept in
    // `event_source_keys[0]` for traceability); collisions are resolved over the whole set.
    let ids = menvane_core::ids::assign(menvane_core::ids::EPISODE_PREFIX, turns.iter().map(|t| t.id.as_str()));
    for turn in &mut turns {
        turn.id = ids[&turn.id].clone();
    }
    turns.sort_by(|a, b| (a.started_at_ms, &a.id).cmp(&(b.started_at_ms, &b.id)));
    turns
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ev(key: &str, session: &str, parent: Option<&str>, at: i64, kind: EventKind) -> TranscriptEvent {
        TranscriptEvent {
            source_key: key.into(),
            agent: "a".into(),
            session_id: session.into(),
            parent_session_id: parent.map(str::to_string),
            project_id: Some("p".into()),
            project_name: None,
            cwd: None,
            machine: "m".into(),
            occurred_at_ms: at,
            kind,
            content: key.into(),
            tool_call_id: None,
        }
    }
    #[test]
    fn boundaries_compaction_and_subagent() {
        use EventKind::*;
        let events = vec![
            ev("u1", "root", None, 0, UserInput),
            ev("c", "root", None, 1, Compaction),
            ev("child", "child", Some("root"), 2, SubagentStart),
            ev("child-input", "child", Some("root"), 3, UserInput),
            ev("child-output", "child", Some("root"), 4, Response),
            ev("u2", "root", None, 5, UserInput),
            ev("end", "root", None, 6, SessionEnd),
        ];
        let turns = segment(&events, 10);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].end, TurnEnd::NextInput);
        assert_eq!(turns[0].event_source_keys, ["u1", "c", "child", "child-input", "child-output"]);
        assert_eq!(turns[1].end, TurnEnd::SessionEnd);
        assert_eq!(turns[1].event_source_keys, ["u2", "end"]);
        assert_eq!(segment(&events, 10), turns);
    }
    #[test]
    fn background_subagent_stays_in_the_turn_that_started_it() {
        use EventKind::*;
        let events = vec![
            ev("u1", "root", None, 0, UserInput),
            ev("child", "child", Some("root"), 1, SubagentStart),
            ev("u2", "root", None, 5, UserInput),
            ev("child-work", "child", Some("root"), 6, ToolCall),
            ev("grandchild", "grand", Some("child"), 7, ToolCall),
            ev("r2", "root", None, 8, Response),
        ];
        let turns = segment(&events, 100);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].event_source_keys, ["u1", "child", "child-work", "grandchild"]);
        assert_eq!(turns[0].ended_at_ms, 7);
        assert_eq!(turns[1].event_source_keys, ["u2", "r2"]);
    }
    #[test]
    fn events_before_the_first_root_input_are_not_glued_to_it() {
        use EventKind::*;
        let events = vec![
            ev("early-response", "root", None, 0, Response),
            ev("early-child", "child", Some("root"), 1, ToolCall),
            ev("u1", "root", None, 5, UserInput),
            ev("r1", "root", None, 6, Response),
        ];
        let turns = segment(&events, 100);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].event_source_keys, ["u1", "r1"]);
    }
    #[test]
    fn inactivity_has_stable_end() {
        use EventKind::*;
        let events = vec![
            ev("u1", "root", None, 1, UserInput),
            ev("r", "root", None, 2, Response),
            ev("u2", "root", None, 20, UserInput),
        ];
        let turns = segment(&events, 10);
        assert_eq!(turns[0].end, TurnEnd::Inactivity);
        assert_eq!(turns[0].ended_at_ms, 12);
        assert_eq!(turns[1].end, TurnEnd::Inactivity);
        assert_eq!(turns[1].ended_at_ms, 30);
    }
    #[test]
    fn turn_ids_are_short_hashes_of_the_first_input_and_stable() {
        use EventKind::*;
        let events = vec![ev("u1", "root", None, 0, UserInput), ev("u2", "root", None, 5, UserInput)];
        let turns = segment(&events, 100);
        for turn in &turns {
            assert!(turn.id.starts_with("e-") && turn.id.len() == 8, "{}", turn.id);
        }
        assert_eq!(turns[0].event_source_keys[0], "u1");
        assert_eq!(turns[0].id, menvane_core::ids::derive("e", "u1", |_| false));
        assert_ne!(turns[0].id, turns[1].id);
        assert_eq!(segment(&events, 100), turns);
    }
}
