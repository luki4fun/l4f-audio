//! What an error from an open device stream means: a glitch it plays on after, or a stream that
//! has to be opened again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::ErrorKind;
use tracing::{error, warn};

/// Glitches are said in the log at most this often, with their count since.
const GLITCH_LOG_GAP: Duration = Duration::from_secs(10);

/// Whether a stream that reported `kind` is lost. cpal says three things of a stream that goes
/// on: it ran dry or over (cpal has it running again by itself), it follows the system to
/// another device, or its thread got no real-time priority. Every other kind is a stream that
/// will not call back again. Opening again after an xrun cost up to seconds of silence for a
/// hole of one device period.
pub fn needs_reopen(kind: ErrorKind) -> bool {
    !matches!(
        kind,
        ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied
    )
}

/// The errors of one stream, held by its error callback.
pub(crate) struct StreamErrors {
    /// "playback" or "capture", for the log.
    what: &'static str,
    /// The data callback ran since the last xrun (it sets this).
    alive: Arc<AtomicBool>,
    lost: bool,
    glitches: u32,
    said: Option<Instant>,
}

impl StreamErrors {
    /// For a new stream; the flag is for its data callback to set on every run.
    pub(crate) fn new(what: &'static str) -> (Self, Arc<AtomicBool>) {
        let alive = Arc::new(AtomicBool::new(true));
        let errors = Self {
            what,
            alive: alive.clone(),
            lost: false,
            glitches: 0,
            said: None,
        };
        (errors, alive)
    }

    /// Whether this error loses the stream. True once a stream: a dead one can go on reporting
    /// errors as fast as its thread spins, which would fill the log and mark its successor.
    ///
    /// A second xrun with no data in between is a stream cpal did not get going again.
    pub(crate) fn lose(&mut self, err: &cpal::Error, now: Instant) -> bool {
        if self.lost {
            return false;
        }
        let stuck = err.kind() == ErrorKind::Xrun && !self.alive.swap(false, Ordering::Relaxed);
        if stuck || needs_reopen(err.kind()) {
            error!("audio {} error: {}", self.what, err);
            self.lost = true;
            return true;
        }
        self.glitches += 1;
        if self
            .said
            .is_none_or(|t| now.duration_since(t) >= GLITCH_LOG_GAP)
        {
            warn!(
                count = self.glitches,
                "audio {} goes on after: {}", self.what, err
            );
            self.said = Some(now);
            self.glitches = 0;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 26 hours of a real call log: 40 underruns, each answered by closing the device and
    /// opening it again, 34 s of silence in all.
    #[test]
    fn only_a_lost_stream_is_opened_again() {
        for goes_on in [
            ErrorKind::Xrun,
            ErrorKind::DeviceChanged,
            ErrorKind::RealtimeDenied,
        ] {
            assert!(!needs_reopen(goes_on), "{goes_on:?}");
        }
        for lost in [
            ErrorKind::DeviceNotAvailable,
            ErrorKind::StreamInvalidated,
            ErrorKind::HostUnavailable,
            ErrorKind::DeviceBusy,
            ErrorKind::PermissionDenied,
            ErrorKind::UnsupportedConfig,
            ErrorKind::BackendError,
            ErrorKind::Other,
        ] {
            assert!(needs_reopen(lost), "{lost:?}");
        }
    }

    #[test]
    fn xruns_with_sound_between_them_never_lose_the_stream() {
        let (mut errors, alive) = StreamErrors::new("playback");
        let now = Instant::now();
        for _ in 0..40 {
            assert!(!errors.lose(&ErrorKind::Xrun.into(), now));
            // The data callback, back after cpal's own recovery
            alive.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_second_xrun_with_no_data_between_loses_it() {
        let (mut errors, _alive) = StreamErrors::new("playback");
        let now = Instant::now();
        assert!(!errors.lose(&ErrorKind::Xrun.into(), now));
        // Not an xrun: says nothing about the data coming back
        assert!(!errors.lose(&ErrorKind::RealtimeDenied.into(), now));
        assert!(errors.lose(&ErrorKind::Xrun.into(), now));
    }

    /// A sound server that restarted leaves cpal's thread erroring in a tight loop.
    #[test]
    fn a_stream_is_lost_once() {
        let (mut errors, _alive) = StreamErrors::new("capture");
        let now = Instant::now();
        assert!(errors.lose(&ErrorKind::BackendError.into(), now));
        assert!(!errors.lose(&ErrorKind::BackendError.into(), now));
        assert!(!errors.lose(&ErrorKind::Xrun.into(), now));
    }

    #[test]
    fn glitches_are_said_now_and_then_with_their_count() {
        let (mut errors, alive) = StreamErrors::new("playback");
        let start = Instant::now();
        let mut glitch = |after: Duration| {
            assert!(!errors.lose(&ErrorKind::Xrun.into(), start + after));
            alive.store(true, Ordering::Relaxed);
            errors.glitches
        };
        assert_eq!(glitch(Duration::ZERO), 0, "the first is said at once");
        assert_eq!(glitch(Duration::from_secs(1)), 1);
        assert_eq!(glitch(Duration::from_secs(9)), 2);
        assert_eq!(glitch(GLITCH_LOG_GAP), 0, "and then all of them");
    }
}
