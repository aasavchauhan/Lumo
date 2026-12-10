//! A countdown: runs, pauses, ends. Times are in ms on Windows' uptime
//! clock, which also runs while the PC sleeps.

use std::sync::Mutex;
use std::time::Duration;

use windows::Win32::System::SystemInformation::GetTickCount64;

use crate::events::{AppEvent, EventSender};

const MINUTE_MS: u64 = 60_000;
/// The waiting thread looks at the clock at least this often, so a timer
/// that ran out while the PC slept is noticed soon after it wakes.
const LOOK_MS: u64 = 20_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    Running { end: u64 },
    Paused { left: u64 },
    /// Ran out, not yet dismissed.
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Timer {
    pub state: State,
    pub minutes: u32,
    /// Counts starts, so an end set before a pause or a stop is ignored.
    pub run: u64,
}

impl Timer {
    pub fn start(self, minutes: u32, now: u64) -> Timer {
        Timer { state: State::Running { end: now + u64::from(minutes) * MINUTE_MS }, minutes, run: self.run + 1 }
    }

    pub fn pause_or_go_on(self, now: u64) -> Timer {
        match self.state {
            State::Running { end } => Timer { state: State::Paused { left: end.saturating_sub(now) }, ..self },
            State::Paused { left } => Timer { state: State::Running { end: now + left }, run: self.run + 1, ..self },
            _ => self,
        }
    }

    pub fn stop(self) -> Timer {
        Timer { state: State::Idle, ..self }
    }

    /// The wait begun as `run` is over: the timer's end, unless it was
    /// paused, stopped or started again since.
    pub fn ended(self, run: u64) -> Option<Timer> {
        (run == self.run && matches!(self.state, State::Running { .. })).then_some(Timer { state: State::Done, ..self })
    }

    /// What is left, while there is a countdown.
    pub fn left(self, now: u64) -> Option<u64> {
        match self.state {
            State::Running { end } => Some(end.saturating_sub(now)),
            State::Paused { left } => Some(left),
            State::Idle | State::Done => None,
        }
    }

    /// How much is left, 1 to 0.
    pub fn fraction(self, now: u64) -> f32 {
        let total = u64::from(self.minutes.max(1)) * MINUTE_MS;
        self.left(now).map_or(0.0, |l| l as f32 / total as f32).clamp(0.0, 1.0)
    }
}

/// "24:59", "1:00:00"; a started second counts whole.
pub fn left_text(ms: u64) -> String {
    let s = ms.div_ceil(1000);
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

pub fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// The timer as the Widgets tab last left it, for the Home tab's read-only
/// status tile. The Widgets tab updates it at every change.
static CURRENT: Mutex<Timer> = Mutex::new(Timer { state: State::Idle, minutes: 0, run: 0 });

/// The timer as the Widgets tab last left it.
pub fn current() -> Timer {
    CURRENT.lock().map(|t| *t).unwrap_or_default()
}

/// Remember the timer's new state (called by the Widgets tab).
pub fn remember(t: Timer) {
    if let Ok(mut g) = CURRENT.lock() {
        *g = t;
    }
}

/// Sends `TimerEnded` when the running `t` runs out.
pub fn wait(t: Timer, tx: EventSender) {
    let State::Running { end } = t.state else { return };
    crate::net::spawn("timer", move || {
        loop {
            let left = end.saturating_sub(now_ms());
            if left == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(left.min(LOOK_MS)));
        }
        tx.send(AppEvent::TimerEnded(t.run));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing_keeps_what_is_left() {
        let t = Timer::default().start(5, 1_000);
        assert_eq!(t.left(61_000), Some(240_000));
        let p = t.pause_or_go_on(61_000);
        assert_eq!(p.left(900_000), Some(240_000));
        let on = p.pause_or_go_on(900_000);
        assert_eq!((on.left(900_000), on.left(1_020_000)), (Some(240_000), Some(120_000)));
        assert!((on.fraction(900_000) - 0.8).abs() < 0.001);
    }

    #[test]
    fn only_the_current_runs_end_counts() {
        let t = Timer::default().start(5, 0);
        assert_eq!(t.ended(t.run).map(|t| t.state), Some(State::Done));
        assert_eq!(t.pause_or_go_on(10).ended(t.run), None);
        let resumed = t.pause_or_go_on(10).pause_or_go_on(20);
        assert_eq!(resumed.ended(t.run), None);
        assert_eq!(t.stop().ended(t.run), None);
        assert_eq!(t.start(15, 50).ended(t.run), None);
    }

    #[test]
    fn the_countdown_reads_like_a_clock() {
        assert_eq!(left_text(25 * 60_000), "25:00");
        assert_eq!(left_text(59_001), "1:00");
        assert_eq!(left_text(9_000), "0:09");
        assert_eq!(left_text(60 * 60_000), "1:00:00");
        assert_eq!(left_text(0), "0:00");
    }
}
