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
    /// The source activation that commissioned this reader. Obtain the
    /// complete feed from Loops::sources, including on a host restart.
    pub activation: String,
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
    /// The source changed during a read. Neither failure nor recovery.
    pub superseded: bool,
    /// The events new to the inbox, a gap among them.
    pub taken: usize,
    /// More events follow at once.
    pub more: bool,
}

impl crate::LoopState {
    pub(crate) fn sources(&self) -> Result<Sources, LoopError> {
        let state = self;
        let Some(activation) = state.active_token() else {
            return Ok(Sources::default());
        };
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
                    activation: activation.clone(),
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
}

impl Loops {
    /// What loop `name` takes events from, read once from its state.
    pub fn sources(&self, name: &LoopName) -> Result<Sources, LoopError> {
        self.state_now(name)?.sources()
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
        let original = self.state_now(name)?;
        let key = feed.key();
        let active = original.active_token();
        let current = |state: &crate::LoopState| {
            active.as_ref() == Some(&feed.activation)
                && active == state.active_token()
                && matches!(state.status, Status::Running | Status::Paused { .. })
                && state
                    .active
                    .as_ref()
                    .is_some_and(|r| state.connections.get(r) == original.connections.get(r))
                && state.cursors.get(&key) == original.cursors.get(&key)
        };
        let named=original.active_file().transpose()?.is_some_and(|file| {
            file.on.iter().any(|source|{
                matches!(source,Trigger::Feed{connector,feed:named} if connector==&feed.connector && named==&feed.feed)
            })
        });
        if !current(&original) || !named {
            return Ok(Polled {
                superseded: true,
                ..Default::default()
            });
        }
        let result = self
            .read_page(name, feed, wait, &original)
            .and_then(|page| self.take_page(name, feed, &original, page, &current));
        let Err(error) = result else {
            return result;
        };
        let why = error.to_string();
        let at = stamp(crate::now());
        // Failure reporting is best effort, only for the source read.
        let reported = self.decide_now(name, |state| {
            if !current(state) {
                return Ok(Decision::answer(false));
            }
            if state.feeds_failing.get(&key).is_some_and(|f| f.why == why) {
                return Ok(Decision::answer(true));
            }
            Ok(Decision::commit(
                vec![RecordEvent::FeedFailing {
                    feed: key.clone(),
                    why: why.clone(),
                    at: at.clone(),
                }],
                true,
            ))
        });
        if matches!(reported, Ok((_, false))) {
            return Ok(Polled {
                superseded: true,
                ..Default::default()
            });
        }
        Err(error)
    }

    fn read_page(
        &self,
        name: &LoopName,
        feed: &Feed,
        wait: Duration,
        state: &crate::LoopState,
    ) -> Result<runx_runtime::FeedPage, LoopError> {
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
        self.orchestrator
            .read_feed(&FeedRead {
                connector: &feed.connector,
                feed: &feed.feed,
                cursor: cursor.as_ref(),
                wait: Some(wait),
                authority: authority.as_ref(),
                env: &self.env,
                workspace: &self.cwd,
            })
            .map_err(|why| LoopError::Runtime(format!("feed {feed}: {why}")))
    }

    fn take_page(
        &self,
        name: &LoopName,
        feed: &Feed,
        state: &crate::LoopState,
        page: runx_runtime::FeedPage,
        current: &impl Fn(&crate::LoopState) -> bool,
    ) -> Result<Polled, LoopError> {
        let key = feed.key();
        let check = |latest: &crate::LoopState| {
            if current(latest) {
                Ok(())
            } else {
                Err(LoopError::Moved(name.to_string()))
            }
        };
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
            if self.put_if(name, &event, check)? == Committed::Done {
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
            if self.put_if(name, &event, check)? == Committed::Done {
                taken += 1;
            }
        }
        let next = page
            .cursor
            .map(|next| serde_json::to_string(&next))
            .transpose()
            .map_err(|error| LoopError::json("a feed's cursor", &error))?;
        self.decide_now(name, |latest| {
            check(latest)?;
            let mut facts = Vec::new();
            let at = stamp(crate::now());
            if let Some(cursor) = &next
                && from.as_ref() != Some(cursor)
            {
                facts.push(RecordEvent::Cursor {
                    feed: key.clone(),
                    cursor: cursor.clone(),
                    at: at.clone(),
                });
            }
            if latest.feeds_failing.contains_key(&key) {
                facts.push(RecordEvent::FeedReads {
                    feed: key.clone(),
                    at,
                });
            }
            Ok(Decision::commit(facts, ()))
        })?;
        Ok(Polled {
            superseded: false,
            taken,
            more: page.more,
        })
    }
}
