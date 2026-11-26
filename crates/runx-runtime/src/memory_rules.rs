//! The person's standing rules where a run works (memory-scope.md): their
//! words kept as a mandate or a procedure, read once as a root run starts,
//! under its own authority, and given to every turn of it, at any depth,
//! beside the instruction files. runx reads them as its own, through no call,
//! as it reads memory for the person's view, and each stream only where the
//! run's terms let a call read it: a run its host gives no authority reads
//! none. They read to a turn as memory's index gives them, one entry per
//! stream and purpose, its header and lines as its summary, its entries
//! whole as its data.

use std::collections::BTreeMap;

use runx_contracts::{AuthorityBounds, AuthorityVerb, ContextEntry};
use runx_core::policy::ConnectorBoundsComparator;
use serde_json::{Value, json};

use crate::drivers::store::{OwnedEvent, PRIVATE, private_standing};
use crate::loop_file::{MEMORY_PACKAGE, MemoryLevel};
use crate::{RunAuthority, RunxPaths};

/// The purposes that make the person's words a standing rule (memory.md),
/// in the order a turn reads them.
const STANDING: [&str; 2] = ["mandate", "procedure"];
/// The events that hold the person's words.
const WORDS: [&str; 2] = ["memory.remembered", "memory.corrected"];
/// The fewest hex characters of an entry's key a line shows, as memory's
/// index shows them.
const SHORTEST_KEY: usize = 8;
/// The operation a run's own read of a stream's keys is made through.
const LIST: &str = "private/keys.list";
const READ_SCOPE: &str = "store.read";

/// The person's standing rules where a run under `authority` works, at
/// `now`, in the workspace at `paths`: one context entry per stream and
/// purpose, the person's own first, each rule oldest first; none for a run
/// its host gives no authority, or whose terms read no stream of its place.
/// A rule whose end date has passed is left out.
///
/// # Errors
///
/// Returns why the store the rules are kept in can't be read, which no run
/// starts past: it would work without the person's rules.
pub(crate) fn standing_rules(
    env: &BTreeMap<String, String>,
    paths: &RunxPaths,
    authority: Option<&RunAuthority>,
    now: &str,
) -> Result<Vec<ContextEntry>, String> {
    let Some(authority) = authority else {
        return Ok(Vec::new());
    };
    let workspace = crate::workspace_ids::known_id(paths).map_err(|error| error.to_string())?;
    let place = authority
        .memory
        .clone()
        .unwrap_or_else(|| vec![MemoryLevel::Personal, MemoryLevel::Workspace]);
    let mut streams = Vec::new();
    for stream in place
        .iter()
        .filter(|level| level.is_place())
        .filter_map(|level| level.stream("said", workspace.as_deref()))
    {
        if !streams.contains(&stream) && reads(authority, &stream, now) {
            streams.push(stream);
        }
    }
    if streams.is_empty() {
        return Ok(Vec::new());
    }
    let parameters = crate::memory_view::private_parameters(env, paths)?;
    let day = now.get(..10).unwrap_or(now);
    let rules = private_standing(env, &parameters, MEMORY_PACKAGE, &streams)
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|event| {
            WORDS.contains(&event.event_type.as_str())
                && purpose(event).is_some_and(|purpose| STANDING.contains(&purpose))
                && event
                    .valid_until
                    .as_deref()
                    .is_none_or(|until| until >= day)
        })
        .collect::<Vec<_>>();
    // The rules instruct the turn as the project's files do, so they may be
    // sent where those may: `profile.sharing` keeps both on this machine.
    let sharing = match crate::settings::Choice::ProfileSharing.read(env) {
        Ok("local_only") => "local_only",
        Ok(_) => "configured_model",
        Err(error) => return Err(format!("profile.sharing: {error}")),
    };
    entries(&streams, &rules, sharing)
}

/// Whether `authority` lets a call read memory's stream `stream` on the
/// private store: a term of one of its delegations there that reads, and
/// whose bounds cover the read's, its target among them, as admission holds
/// a call to them. The run's packages aren't asked: no package reads them,
/// the turn's model does, as it reads the instruction files.
fn reads(authority: &RunAuthority, stream: &str, now: &str) -> bool {
    let asked = AuthorityBounds {
        operations: vec![LIST.into()],
        scopes: vec![READ_SCOPE.into()],
        targets: vec![format!("{MEMORY_PACKAGE}/{stream}").into()],
        ..AuthorityBounds::default()
    };
    authority
        .delegations
        .iter()
        .filter(|delegation| delegation.connector.as_str() == PRIVATE)
        .filter(|delegation| {
            delegation
                .expires_at
                .as_ref()
                .is_none_or(|expires| expires.as_str() > now)
        })
        .flat_map(|delegation| delegation.terms.iter())
        .any(|term| {
            term.verbs.contains(&AuthorityVerb::Read)
                && ConnectorBoundsComparator::covers_bounds(&asked, &term.bounds)
        })
}

/// The purpose the person's words were kept with.
fn purpose(event: &OwnedEvent) -> Option<&str> {
    event
        .data
        .get("purpose")
        .and_then(|purpose| purpose.as_str())
}

/// The rules, as memory's index gives them: an entry per stream and purpose.
fn entries(
    streams: &[String],
    rules: &[OwnedEvent],
    sharing: &str,
) -> Result<Vec<ContextEntry>, String> {
    let mut entries = Vec::new();
    for stream in streams {
        let held = rules
            .iter()
            .filter(|rule| &rule.stream == stream)
            .collect::<Vec<_>>();
        let keys = held
            .iter()
            .map(|rule| rule.key.as_str())
            .collect::<Vec<_>>();
        for kept_as in STANDING {
            let group = held
                .iter()
                .filter(|rule| purpose(rule) == Some(kept_as))
                .copied()
                .collect::<Vec<_>>();
            if group.is_empty() {
                continue;
            }
            entries.push(entry(stream, kept_as, &group, &keys, sharing)?);
        }
    }
    Ok(entries)
}

/// One stream's rules kept as `kept_as`, under its header, each in its line:
/// `<key>@<version> <date> <summary>`, its key the shortest start, at least
/// 8 characters, that no other rule of its stream shares.
fn entry(
    stream: &str,
    kept_as: &str,
    group: &[&OwnedEvent],
    keys: &[&str],
    sharing: &str,
) -> Result<ContextEntry, String> {
    let header = format!("memory:{stream}");
    let lines = group.iter().map(|rule| {
        let shown = &rule.key[..key_length(&rule.key, keys)];
        let date = text(rule, "date").unwrap_or("undated");
        match text(rule, "summary") {
            Some(summary) => format!("{shown}@{} {date} {summary}", rule.version),
            None => format!("{shown}@{} {date}", rule.version),
        }
    });
    let summary = std::iter::once(header.clone())
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n");
    let data =
        json!({ "entries": group.iter().map(|rule| data_of(stream, rule)).collect::<Vec<_>>() });
    let mut sources = Vec::new();
    for rule in group {
        let named = sources_of(stream, rule);
        for source in named {
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
    }
    let created_at = group
        .iter()
        .map(|rule| rule.committed_at.as_str())
        .max()
        .unwrap_or_default();
    let size = serde_json::to_vec(&data)
        .map_err(|error| error.to_string())?
        .len();
    serde_json::from_value(json!({
        "schema": "runx.context_entry.v1",
        "type": "memory.said",
        "summary": summary,
        "data": data,
        "labels": { "purpose": kept_as, "trust": "person_confirmed", "sharing": sharing },
        "sources": sources,
        "origin": {
            "artifact_id": header,
            "step_id": null,
            "producer": { "skill": "runx", "method": "rules" },
            "created_at": created_at,
            "digest": runx_contracts::digest::sha256_prefixed(summary.as_bytes()),
            "size_bytes": size,
        },
    }))
    .map_err(|error| format!("the person's rules on {stream}: {error}"))
}

/// The shortest start of `key`, at least 8 characters, that no other of
/// `keys` shares.
fn key_length(key: &str, keys: &[&str]) -> usize {
    let shared = keys
        .iter()
        .filter(|other| **other != key)
        .map(|other| {
            key.bytes()
                .zip(other.bytes())
                .take_while(|(left, right)| left == right)
                .count()
        })
        .max()
        .unwrap_or(0);
    (shared + 1).max(SHORTEST_KEY).min(key.len())
}

fn text<'a>(rule: &'a OwnedEvent, field: &str) -> Option<&'a str> {
    rule.data.get(field).and_then(|value| value.as_str())
}

/// A rule as its entry's data holds it, as memory's index holds it.
fn data_of(stream: &str, rule: &OwnedEvent) -> Value {
    let mut data = json!({
        "handle": format!("memory:{stream}#{}@{}", rule.key, rule.version),
        "kind": "said",
        "version": rule.version,
        "type": rule.event_type,
        "date": text(rule, "date"),
        "text": text(rule, "text").unwrap_or_default(),
        "summary": text(rule, "summary"),
        "sources": rule.data.get("sources").map_or_else(|| json!([]), plain),
        "purpose": purpose(rule),
    });
    if let Some(subject) = rule.data.get("subject") {
        data["subject"] = plain(subject);
    }
    if let Some(answers) = rule.data.get("answers") {
        data["answers"] = plain(answers);
    }
    if let Some(until) = &rule.valid_until {
        data["valid_until"] = json!(until);
    }
    data
}

/// A value its store event holds, as JSON.
fn plain(value: &runx_contracts::JsonValue) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Where a rule came from: its sources, or its handle when it names none.
fn sources_of(stream: &str, rule: &OwnedEvent) -> Vec<String> {
    let named = rule
        .data
        .get("sources")
        .and_then(|sources| sources.as_array())
        .map(|sources| {
            sources
                .iter()
                .filter_map(|source| source.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if named.is_empty() {
        vec![format!("memory:{stream}#{}@{}", rule.key, rule.version)]
    } else {
        named
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(stream: &str, key: &str, purpose: &str, committed_at: &str) -> OwnedEvent {
        OwnedEvent {
            stream: stream.to_owned(),
            key: key.to_owned(),
            version: 1,
            event_type: "memory.remembered".to_owned(),
            data: serde_json::from_value(json!({
                "text": format!("Rule {key}."),
                "summary": format!("Rule {key}"),
                "purpose": purpose,
                "date": "2026-11-26",
                "sources": ["conversation"],
            }))
            .unwrap_or_default(),
            committed_at: committed_at.to_owned(),
            valid_until: None,
        }
    }

    fn reading(targets: &[&str]) -> RunAuthority {
        serde_json::from_value(json!({"delegations": [{"connector": "private", "terms": [{
            "verbs": ["read"],
            "bounds": {"operations": ["private/*"], "scopes": ["store.read"], "targets": targets, "packages": ["project:outreach", "runx/memory"]},
        }]}]}))
        .unwrap_or_default()
    }

    /// A line's key is the shortest start no other rule of its stream
    /// shares, at least 8 characters.
    #[test]
    fn a_key_shows_as_short_as_its_stream_allows() {
        let keys = ["aaaaaaaa11", "aaaaaaaa12", "bbbbbbbbbbbb"];
        assert_eq!(key_length("bbbbbbbbbbbb", &keys), 8);
        assert_eq!(key_length("aaaaaaaa11", &keys), 10);
    }

    /// A stream is read only where the run's terms would let a call read it,
    /// whatever packages they name: the turn's model reads the rules.
    #[test]
    fn a_stream_is_read_only_where_a_call_could_read_it() {
        let authority = reading(&["runx/memory/said:brand:ws_1:*"]);
        assert!(reads(
            &authority,
            "said:brand:ws_1:shipwright",
            "2026-11-26T00:00:00Z"
        ));
        assert!(!reads(
            &authority,
            "said:workspace:ws_1",
            "2026-11-26T00:00:00Z"
        ));
        assert!(!reads(
            &authority,
            "said:brand:ws_2:shipwright",
            "2026-11-26T00:00:00Z"
        ));
        let writing: RunAuthority =
            serde_json::from_value(json!({"delegations": [{"connector": "private", "terms": [{
                "verbs": ["write"],
                "bounds": {"operations": ["private/*"], "scopes": ["store.read"], "targets": ["*"]},
            }]}]}))
            .unwrap_or_default();
        assert!(
            !reads(&writing, "said:personal", "2026-11-26T00:00:00Z"),
            "a write term reads nothing"
        );
        assert!(!reads(
            &RunAuthority::default(),
            "said:personal",
            "2026-11-26T00:00:00Z"
        ));
    }

    /// One entry per stream and purpose, mandates first, each rule oldest
    /// first, as memory's index gives them.
    #[test]
    fn rules_read_as_memorys_index_gives_them() -> Result<(), String> {
        let stream = "said:brand:ws_1:shipwright".to_owned();
        let rules = vec![
            rule(&stream, "aaaaaaaa11", "mandate", "2026-11-25T00:00:00Z"),
            rule(&stream, "bbbbbbbbbbbb", "procedure", "2026-11-25T00:00:01Z"),
            rule(&stream, "aaaaaaaa12", "mandate", "2026-11-25T00:00:02Z"),
        ];
        let entries = entries(std::slice::from_ref(&stream), &rules, "configured_model")?;
        assert_eq!(entries.len(), 2);
        let mandates = serde_json::to_value(&entries[0]).map_err(|error| error.to_string())?;
        assert_eq!(mandates["type"], "memory.said");
        assert_eq!(mandates["labels"]["purpose"], "mandate");
        assert_eq!(mandates["labels"]["trust"], "person_confirmed");
        assert_eq!(
            mandates["origin"]["artifact_id"],
            "memory:said:brand:ws_1:shipwright"
        );
        assert_eq!(
            mandates["summary"],
            "memory:said:brand:ws_1:shipwright\naaaaaaaa11@1 2026-11-26 Rule aaaaaaaa11\naaaaaaaa12@1 2026-11-26 Rule aaaaaaaa12"
        );
        assert_eq!(
            mandates["data"]["entries"][0]["handle"],
            "memory:said:brand:ws_1:shipwright#aaaaaaaa11@1"
        );
        let procedures = serde_json::to_value(&entries[1]).map_err(|error| error.to_string())?;
        assert_eq!(procedures["labels"]["purpose"], "procedure");
        Ok(())
    }

    /// The rules go where the project's files may: `profile.sharing` set to
    /// `local_only` keeps them on this machine too.
    #[test]
    fn rules_are_shared_as_the_project_files_are() -> Result<(), String> {
        let stream = "said:workspace:ws_1".to_owned();
        let rules = vec![rule(
            &stream,
            "aaaaaaaa11",
            "mandate",
            "2026-11-25T00:00:00Z",
        )];
        for sharing in ["configured_model", "local_only"] {
            let entries = entries(std::slice::from_ref(&stream), &rules, sharing)?;
            let entry = serde_json::to_value(&entries[0]).map_err(|error| error.to_string())?;
            assert_eq!(entry["labels"]["sharing"], sharing);
        }
        Ok(())
    }
}
