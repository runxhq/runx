//! A loop's feeds (the loop contract's E4). A page of a connector's feed,
//! read after the loop's cursor with no run around it, goes into the loop's
//! inbox: each event once, under the provider's id for it, a gap when the
//! provider can't replay from the cursor, and then the cursor. A page read
//! again after a crash appends nothing twice, and a poll that finds nothing
//! appends nothing at all.

use std::time::Duration;

use runx_contracts::JsonValue;
use runx_runtime::FeedRead;

use crate::file::{LoopFile, LoopName, Trigger};
use crate::pass::stamp;
use crate::records::{InboxEvent, RecordEvent};
use crate::state::Status;
use crate::store::{Committed, Decision};
use crate::{LoopError, Loops};

/// One of a loop's feeds, as its file names it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Feed {
    pub connector: String,
    pub feed: String,
}

impl Feed {
    /// The feed's key in the loop's record, `<connector>/<feed>`.
    fn key(&self) -> String {
        format!("{}/{}", self.connector, self.feed)
    }
}

impl std::fmt::Display for Feed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.connector, self.feed)
    }
}

/// What a loop takes events from while it runs or waits paused, as its
/// revision names them: since what arrives meanwhile is still what wakes it.
/// A stopped loop takes none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    pub feeds: Vec<Feed>,
    /// Each webhook it takes requests on whose token was made, by name,
    /// with the token's digest.
    pub webhooks: std::collections::BTreeMap<String, String>,
}

/// What one poll took into the inbox.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Polled {
    /// The events new to the inbox, a gap among them.
    pub taken: usize,
    /// More events follow at once.
    pub more: bool,
}

impl Loops {
    /// What loop `name` takes events from, read once from its state.
    pub fn sources(&self, name: &LoopName) -> Result<Sources, LoopError> {
        let state = self.state_now(name)?;
        if !matches!(state.status, Status::Running | Status::Paused { .. }) {
            return Ok(Sources::default());
        }
        let Some(file) = state.active_file().transpose()? else {
            return Ok(Sources::default());
        };
        let mut sources = Sources::default();
        for trigger in &file.on {
            match trigger {
                Trigger::Feed { connector, feed } => sources.feeds.push(Feed {
                    connector: connector.clone(),
                    feed: feed.clone(),
                }),
                Trigger::Webhook { name, .. } => {
                    if let Some(digest) = state.tokens.get(name) {
                        sources.webhooks.insert(name.clone(), digest.clone());
                    }
                }
                _ => {}
            }
        }
        Ok(sources)
    }

    /// Each feed `file` names, one its connector here offers.
    pub(crate) fn check_feeds(&self, file: &LoopFile) -> Result<(), LoopError> {
        for trigger in &file.on {
            if let Trigger::Feed { connector, feed } = trigger {
                runx_runtime::feed_offered(&self.env, &self.cwd, connector, feed).map_err(|why| {
                    LoopError::Refused(format!(
                        "it can't start until its feed {connector}/{feed} is one a connector here offers: {why}"
                    ))
                })?;
            }
        }
        Ok(())
    }

    pub(crate) fn feed_setup(
        &self,
        file: &LoopFile,
        connections: Option<&runx_contracts::admission::ConnectionSelections>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<
        (
            Vec<runx_contracts::Readiness>,
            runx_contracts::admission::ConnectionSelections,
        ),
        LoopError,
    > {
        let mut requirements = Vec::new();
        let mut chosen = runx_contracts::admission::ConnectionSelections::new();
        if file
            .on
            .iter()
            .any(|trigger| matches!(trigger, Trigger::Feed { .. }))
        {
            // A feed's read buys nothing: its money limit is zero.
            let authority = self
                .authority(file, None, Some(0), now)
                .map_err(LoopError::Refused)?;
            let authority = connections.map_or_else(
                || authority.clone(),
                |connections| {
                    runx_runtime::RunAuthority::with_connections(authority.clone(), connections)
                },
            );
            for trigger in &file.on {
                if let Trigger::Feed { connector, feed } = trigger {
                    let (rows, choices) = runx_runtime::feed_connector_setup(
                        &self.env,
                        &self.cwd,
                        connector,
                        feed,
                        authority.as_ref(),
                    )
                    .map_err(LoopError::Refused)?;
                    requirements.extend(rows);
                    chosen.extend(choices);
                }
            }
        }
        Ok((requirements, chosen))
    }

    /// Read one page of loop `name`'s `feed` after its cursor, held open as
    /// long as `wait` while nothing has arrived, under the loop's authority,
    /// and take it into the inbox. A read that fails is on the loop's record,
    /// once for each reason, until one succeeds, so a loop that can't hear
    /// its feed says so wherever the loop is read.
    pub fn poll(&self, name: &LoopName, feed: &Feed, wait: Duration) -> Result<Polled, LoopError> {
        let polled = self.read_page(name, feed, wait);
        let key = feed.key();
        let at = stamp(crate::now());
        // Whether it reads is kept as it changes, once. Saying it is best
        // effort: a record that can't be written is the host's to show, with
        // this same reason, and a read that worked stays one.
        let _ = self.decide_now(name, |state| {
            let said = state.feeds_failing.get(&key).map(|failing| &failing.why);
            Ok(match &polled {
                Ok(_) if said.is_some() => Decision::commit(
                    vec![RecordEvent::FeedReads {
                        feed: key.clone(),
                        at: at.clone(),
                    }],
                    (),
                ),
                Err(error) if said != Some(&error.to_string()) => Decision::commit(
                    vec![RecordEvent::FeedFailing {
                        feed: key.clone(),
                        why: error.to_string(),
                        at: at.clone(),
                    }],
                    (),
                ),
                _ => Decision::answer(()),
            })
        });
        polled
    }

    fn read_page(&self, name: &LoopName, feed: &Feed, wait: Duration) -> Result<Polled, LoopError> {
        let state = self.state_now(name)?;
        let file = state
            .active_file()
            .transpose()?
            .ok_or_else(|| LoopError::Refused(format!("loop {name} hasn't started")))?;
        let key = feed.key();
        let cursor = state
            .cursors
            .get(&key)
            .map(|text| serde_json::from_str::<JsonValue>(text))
            .transpose()
            .map_err(|error| LoopError::json("a feed's cursor", &error))?;
        let authority = self
            .authority(&file, None, Some(0), crate::now())
            .map_err(LoopError::Refused)?;
        let authority = state
            .active
            .as_ref()
            .and_then(|revision| state.connections.get(revision))
            .map_or_else(
                || authority.clone(),
                |connections| {
                    runx_runtime::RunAuthority::with_connections(authority.clone(), connections)
                },
            );
        let page = self
            .orchestrator
            .read_feed(&FeedRead {
                connector: &feed.connector,
                feed: &feed.feed,
                cursor: cursor.as_ref(),
                wait: Some(wait),
                authority: authority.as_ref(),
                env: &self.env,
                workspace: &self.cwd,
            })
            .map_err(|why| LoopError::Runtime(format!("feed {feed}: {why}")))?;
        let mut taken = 0;
        for event in page.events {
            let data = serde_json::to_value(&event.data)
                .map_err(|error| LoopError::json("a feed's event", &error))?;
            let event = InboxEvent::Feed {
                identity: format!("feed/{key}/{}", event.id),
                connector: feed.connector.clone(),
                feed: feed.feed.clone(),
                event_id: event.id,
                data,
            };
            if self.put(name, &event)? == Committed::Done {
                taken += 1;
            }
        }
        let from = state.cursors.get(&key).cloned();
        if page.gap {
            let event = InboxEvent::Gap {
                identity: format!("gap/{key}/{}", from.as_deref().unwrap_or("start")),
                connector: feed.connector.clone(),
                feed: feed.feed.clone(),
                cursor: from.clone(),
            };
            if self.put(name, &event)? == Committed::Done {
                taken += 1;
            }
        }
        if let Some(next) = page.cursor {
            let next = serde_json::to_string(&next)
                .map_err(|error| LoopError::json("a feed's cursor", &error))?;
            if from.as_ref() != Some(&next) {
                self.move_cursor(name, key, next)?;
            }
        }
        Ok(Polled {
            taken,
            more: page.more,
        })
    }

    /// Record that `key`'s events are taken up to `cursor`, as the loop's
    /// record stands when it's written.
    fn move_cursor(&self, name: &LoopName, key: String, cursor: String) -> Result<(), LoopError> {
        self.note(
            name,
            vec![RecordEvent::Cursor {
                feed: key,
                cursor,
                at: stamp(crate::now()),
            }],
        )
        .map(drop)
    }
}
