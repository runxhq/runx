//! Each feed a served loop takes events from, read on its own thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration as StdDuration;

use runx_loops::Feed;
use runx_runtime::WorkspaceEnv;

use super::troubles::troubled;
use super::{Bell, Key, Ringer, log, off, pause};

/// How long a feed's read may be held open while nothing arrives: within
/// the time a provider's call is given.
const FEED_WAIT: StdDuration = StdDuration::from_secs(50);
/// The least time between a feed's reads that found nothing, for a provider
/// that answers at once rather than holding the read.
const FEED_PACE: StdDuration = StdDuration::from_secs(30);
/// How long a feed that failed waits before it's read again, at first and
/// at most, doubling between.
const FEED_RETRY: (StdDuration, StdDuration) =
    (StdDuration::from_secs(30), StdDuration::from_secs(600));

/// Read one loop's feed on its own thread until `stop` or `off`: each page
/// held open as long as its provider allows, the loop marked due when one
/// put events in its inbox, a page that found nothing followed by the next
/// no sooner than the pace, and a read that failed tried again later, said
/// once until it reads again.
pub(super) fn read_feed(reading: (Key, Feed), bell: Ringer, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let ((location, name), feed) = &reading;
        let stopped = || stop.load(Ordering::Relaxed) || off(&bell);
        let stopped_in = |state: &Bell| stop.load(Ordering::Relaxed) || state.off;
        let mut loops = None;
        let mut failing: Option<(String, StdDuration)> = None;
        while !stopped() {
            let started = std::time::Instant::now();
            let read = match loops.take() {
                Some(loops) => Ok(loops),
                None => WorkspaceEnv::load_located(location)
                    .map_err(|error| error.to_string())
                    .and_then(|workspace| crate::loops::open(&workspace)),
            }
            .and_then(|opened: runx_loops::Loops| {
                let polled = opened
                    .poll(name, feed, FEED_WAIT)
                    .map_err(|error| error.to_string());
                loops = Some(opened);
                polled
            });
            if stopped() {
                break;
            }
            match read {
                Ok(polled) if polled.superseded => {
                    // The listing replaces this activation, even when
                    // both the loop and feed names are unchanged.
                    pause(&bell, FEED_PACE, stopped_in);
                }
                Ok(polled) => {
                    if failing.take().is_some() {
                        log(&format!("{name} reads feed {feed} again"));
                    }
                    troubled(
                        &bell,
                        &location.workspace,
                        Some(name),
                        Some((feed, Some(&stop))),
                        None,
                    );
                    if polled.taken > 0 {
                        log(&format!("{name}: {} new from feed {feed}", polled.taken));
                        let (state, signal) = &*bell;
                        if let Ok(mut state) = state.lock() {
                            state.due.insert((location.clone(), name.clone()));
                        }
                        signal.notify_all();
                    }
                    if !polled.more {
                        pause(
                            &bell,
                            FEED_PACE.saturating_sub(started.elapsed()),
                            stopped_in,
                        );
                    }
                }
                Err(why) => {
                    let wait = match &failing {
                        Some((said, wait)) if *said == why => (*wait * 2).min(FEED_RETRY.1),
                        _ => {
                            log(&format!("{name} couldn't read feed {feed}: {why}"));
                            troubled(
                                &bell,
                                &location.workspace,
                                Some(name),
                                Some((feed, Some(&stop))),
                                Some(why.clone()),
                            );
                            FEED_RETRY.0
                        }
                    };
                    failing = Some((why, wait));
                    loops = None;
                    pause(&bell, wait, stopped_in);
                }
            }
        }
    });
}
