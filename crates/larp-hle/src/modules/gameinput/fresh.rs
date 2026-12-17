//! Frame-tick-synchronized input polling (`LARP_INPUT_POLL_AT_TICK`).
//!
//! Wakes the input poller immediately before each game simulation tick (right
//! after latency sleep) with a 2 ms ceiling so controller and keyboard readings
//! arrive aligned to the tick instead of with up to 8 ms of cadence jitter.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

pub const MOST_WAIT: Duration = Duration::from_millis(2);

#[derive(Default)]
struct Turns {
    asked: u64,
    served: u64,
}

pub struct Fresh {
    turns: Mutex<Turns>,
    wake: Condvar,
    done: Condvar,
}

impl Fresh {
    pub const fn new() -> Fresh {
        Fresh {
            turns: Mutex::new(Turns {
                asked: 0,
                served: 0,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
        }
    }

    fn turns(&self) -> MutexGuard<'_, Turns> {
        self.turns.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn next_turn(&self, period: Duration) -> u64 {
        let turns = self.turns();
        let turns = if turns.asked == turns.served {
            self.wake
                .wait_timeout_while(turns, period, |t| t.asked == t.served)
                .unwrap_or_else(PoisonError::into_inner)
                .0
        } else {
            turns
        };
        turns.asked
    }

    pub fn served(&self, turn: u64) {
        let mut turns = self.turns();
        turns.served = turns.served.max(turn);
        self.done.notify_all();
    }

    pub fn ask(&self, most: Duration) -> bool {
        let mut turns = self.turns();
        turns.asked += 1;
        let mine = turns.asked;
        self.wake.notify_one();
        let turns = self
            .done
            .wait_timeout_while(turns, most, |t| t.served < mine)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        turns.served >= mine
    }
}

impl Default for Fresh {
    fn default() -> Self {
        Fresh::new()
    }
}

pub static FRESH: Fresh = Fresh::new();
pub static POLLING: AtomicBool = AtomicBool::new(false);

static ASKED: AtomicU64 = AtomicU64::new(0);
static IN_TIME: AtomicU64 = AtomicU64::new(0);
static WAITED_US: AtomicU64 = AtomicU64::new(0);

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::on_default_true("LARP_INPUT_POLL_AT_TICK");
        tracing::info!(
            on,
            "input: tick-synchronized pad/keyboard polling (LARP_INPUT_POLL_AT_TICK=0 disables)"
        );
        on
    })
}

/// Requests a fresh poll immediately before a game simulation tick (bounded to 2 ms).
pub fn before_tick() {
    if !POLLING.load(Relaxed) || !on() {
        return;
    }
    let _zone = larp_tracy::zone!("input: fresh reading before tick");
    let began = Instant::now();
    let came = FRESH.ask(MOST_WAIT);
    ASKED.fetch_add(1, Relaxed);
    IN_TIME.fetch_add(u64::from(came), Relaxed);
    WAITED_US.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn tick_request_wakes_poller_and_completes_before_timeout() {
        let fresh = Arc::new(Fresh::new());
        let poller = Arc::clone(&fresh);
        let handle = std::thread::spawn(move || {
            let turn = poller.next_turn(Duration::from_secs(2));
            poller.served(turn);
        });
        assert!(fresh.ask(Duration::from_millis(500)));
        handle.join().unwrap();
    }
}
