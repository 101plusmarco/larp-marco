//! Hold back the keyboard's stand-in gamepad when the controller in use drops
//! out, so the title sees zero gamepads and presents its own "controller
//! disconnected" pause screen instead of seamlessly continuing play.
//!
//! "In use" is taken from the shared [`super::last_input`] tracker so button
//! prompts and the drop-out hold always agree on which device the player used
//! last. A subsequent keyboard/mouse input brings back the stand-in gamepad; a
//! controller reconnecting clears the hold immediately.

use super::LastInput;

/// Host input snapshot observed on one poll tick.
#[derive(Clone, Copy)]
pub(super) struct Seen {
    /// Whether any physical host gamepad is currently connected.
    pub any_pad: bool,
    /// Last active input device, including this poll's events.
    pub last: Option<LastInput>,
    /// Whether F10 or pipeline prewarm currently owns input.
    pub blocked: bool,
}

#[derive(Default)]
pub(super) struct DropPause {
    had_pad: bool,
    held: bool,
}

impl DropPause {
    /// Advances the drop-out hold state for one poll and returns `true` while
    /// the keyboard stand-in gamepad should remain disconnected.
    pub(super) fn poll(&mut self, seen: Seen) -> bool {
        let lost = self.had_pad && !seen.any_pad;
        let found = !self.had_pad && seen.any_pad;
        self.had_pad = seen.any_pad;

        if self.held {
            if found {
                tracing::info!("input: a pad connected after the pad in use dropped out");
                self.held = false;
            } else if seen.last == Some(LastInput::KeyboardMouse) {
                tracing::info!(
                    "input: keyboard or mouse used after pad drop-out; connecting stand-in gamepad"
                );
                self.held = false;
            }
        } else if lost && !seen.blocked && !matches!(seen.last, None | Some(LastInput::KeyboardMouse)) {
            tracing::info!(
                "input: pad in use dropped out; holding stand-in gamepad so title shows disconnected screen"
            );
            self.held = true;
        }
        self.held
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAD: Seen = Seen {
        any_pad: true,
        last: Some(LastInput::Pad),
        blocked: false,
    };
    const GONE: Seen = Seen {
        any_pad: false,
        ..PAD
    };
    const KBM: Seen = Seen {
        any_pad: false,
        last: Some(LastInput::KeyboardMouse),
        blocked: false,
    };

    #[test]
    fn pad_in_use_drop_holds_stand_in_until_kbm_or_reconnect() {
        let mut p = DropPause::default();
        assert!(!p.poll(PAD));
        assert!((0..64).all(|_| p.poll(GONE)));
        assert!(!p.poll(KBM));
        assert!(!p.poll(KBM));

        // Reconnect and drop again.
        assert!(!p.poll(PAD));
        assert!(p.poll(GONE));
        assert!(!p.poll(PAD));
        assert!(p.poll(GONE));
    }

    #[test]
    fn playstation_pad_also_triggers_drop_hold() {
        let mut p = DropPause::default();
        assert!(!p.poll(Seen {
            last: Some(LastInput::PlayStationPad),
            ..PAD
        }));
        assert!(p.poll(Seen {
            last: Some(LastInput::PlayStationPad),
            ..GONE
        }));
    }

    #[test]
    fn no_hold_for_idle_pad_or_blocked_input() {
        // KB+M was used last.
        let mut p = DropPause::default();
        p.poll(Seen {
            last: Some(LastInput::KeyboardMouse),
            ..PAD
        });
        assert!(!p.poll(KBM));

        // Nothing used yet.
        let mut p = DropPause::default();
        p.poll(Seen { last: None, ..PAD });
        assert!(!p.poll(Seen { last: None, ..GONE }));

        // Blocked by F10 or pipeline hold.
        let mut p = DropPause::default();
        p.poll(PAD);
        assert!(!p.poll(Seen {
            blocked: true,
            ..GONE
        }));
        assert!(!p.poll(GONE));

        // Started without any pad.
        let mut p = DropPause::default();
        assert!(!p.poll(GONE));
    }
}
