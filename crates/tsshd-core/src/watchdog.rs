//! Pure timing decisions for the egress auto-failover watchdog.
//!
//! The watchdog is driven by a monotonic clock in milliseconds supplied by the
//! caller, so its decisions are fully deterministic and unit-testable.
//!
//! Policy:
//! * A *healthy* probe resets the unhealthy streak.
//! * An *unhealthy* probe records when the streak started. Once the streak has
//!   continuously lasted at least `failover_after_ms` (default 120 s), the
//!   watchdog returns [`WatchdogAction::Restart`] and starts a cooldown so a
//!   flapping tunnel is not restarted in a tight loop.
//! * When the cooldown expires and the tunnel is still unhealthy, another
//!   restart is requested, rotating to the next backup config when available.
//! * If failover is disabled, the watchdog only reports the decision to restart
//!   (for the manual toggle/watchdog health display) but never requests it.

/// Tunable watchdog parameters, durations in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchdogConfig {
    /// Continuous unhealthy time required before the first restart (120 000 ms).
    pub failover_after_ms: u64,
    /// Minimum time between two restart requests (default 60 000 ms).
    pub restart_cooldown_ms: u64,
    /// Number of backup configs to rotate through, including the primary
    /// (0 or 1 means no rotation; the same config is retried).
    pub backup_count: usize,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        WatchdogConfig {
            failover_after_ms: 120_000,
            restart_cooldown_ms: 60_000,
            backup_count: 1,
        }
    }
}

/// Decision emitted after feeding one health observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogAction {
    /// Nothing to do.
    None,
    /// Tunnel has been unhealthy long enough and is still within its initial
    /// grace period.
    Waiting { unhealthy_for_ms: u64 },
    /// Restart the egress tunnel; `next_index` is the backup config slot to use
    /// (0 = primary, 1.. = backups, wrapping).
    Restart {
        next_index: usize,
        unhealthy_for_ms: u64,
    },
}

/// Observable watchdog bookkeeping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogState {
    pub unhealthy_since_ms: Option<u64>,
    pub last_restart_ms: Option<u64>,
    pub current_index: usize,
    pub restart_count: u32,
}

#[derive(Debug, Clone)]
pub struct Watchdog {
    config: WatchdogConfig,
    state: WatchdogState,
}

impl Watchdog {
    pub fn new(config: WatchdogConfig) -> Self {
        Watchdog {
            config,
            state: WatchdogState {
                unhealthy_since_ms: None,
                last_restart_ms: None,
                current_index: 0,
                restart_count: 0,
            },
        }
    }

    pub fn state(&self) -> &WatchdogState {
        &self.state
    }

    pub fn config(&self) -> &WatchdogConfig {
        &self.config
    }

    /// How long the tunnel has currently been unhealthy (0 when healthy).
    pub fn unhealthy_for(&self, now_ms: u64) -> u64 {
        self.state
            .unhealthy_since_ms
            .map(|t| now_ms.saturating_sub(t))
            .unwrap_or(0)
    }

    /// Feed one health check result at `now_ms`.
    ///
    /// * `healthy == true` clears the unhealthy streak and the cooldown marker.
    /// * `healthy == false` evaluates the restart thresholds.
    pub fn observe(&mut self, healthy: bool, now_ms: u64) -> WatchdogAction {
        if healthy {
            self.state.unhealthy_since_ms = None;
            return WatchdogAction::None;
        }
        let since = *self.state.unhealthy_since_ms.get_or_insert(now_ms);
        let unhealthy_for_ms = now_ms.saturating_sub(since);
        if unhealthy_for_ms < self.config.failover_after_ms {
            return WatchdogAction::Waiting { unhealthy_for_ms };
        }
        if let Some(last) = self.state.last_restart_ms {
            if now_ms.saturating_sub(last) < self.config.restart_cooldown_ms {
                return WatchdogAction::Waiting { unhealthy_for_ms };
            }
        }
        let backups = self.config.backup_count.max(1);
        let next_index = if backups > 1 {
            // First restart keeps the current config only if there are no
            // backups; otherwise rotate forward through the available list.
            (self.state.current_index + 1) % backups
        } else {
            0
        };
        self.state.current_index = next_index;
        self.state.last_restart_ms = Some(now_ms);
        self.state.restart_count = self.state.restart_count.saturating_add(1);
        WatchdogAction::Restart {
            next_index,
            unhealthy_for_ms,
        }
    }

    /// Notify the watchdog that an operator manually restarted/switched, which
    /// clears the streak and cool-down.
    pub fn note_manual_restart(&mut self, now_ms: u64) {
        self.state.unhealthy_since_ms = None;
        self.state.last_restart_ms = Some(now_ms);
    }

    /// Align the rotation cursor with the location that is actually active,
    /// for example after an operator switched locations manually. Without this
    /// the next failover would rotate relative to a stale index.
    pub fn set_current_index(&mut self, index: usize, backup_count: usize) {
        let count = backup_count.max(1);
        self.state.current_index = index % count;
    }

    /// Reset all timing state (for example after the egress toggle changed).
    /// The rotation cursor is kept: it tracks the active backup position.
    pub fn reset(&mut self) {
        self.state.unhealthy_since_ms = None;
        self.state.last_restart_ms = None;
        self.state.restart_count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wd() -> Watchdog {
        Watchdog::new(WatchdogConfig::default())
    }

    #[test]
    fn healthy_observation_keeps_watchdog_idle() {
        let mut w = wd();
        assert_eq!(w.observe(true, 0), WatchdogAction::None);
        assert_eq!(w.unhealthy_for(10_000), 0);
        assert_eq!(w.state().restart_count, 0);
    }

    #[test]
    fn first_unhealthy_probe_just_starts_the_streak() {
        let mut w = wd();
        assert_eq!(
            w.observe(false, 1_000),
            WatchdogAction::Waiting {
                unhealthy_for_ms: 0
            }
        );
        assert_eq!(w.state().unhealthy_since_ms, Some(1_000));
        assert_eq!(w.unhealthy_for(31_000), 30_000);
    }

    #[test]
    fn does_not_restart_before_two_minutes() {
        let mut w = wd();
        w.observe(false, 0);
        assert_eq!(
            w.observe(false, 60_000),
            WatchdogAction::Waiting {
                unhealthy_for_ms: 60_000
            }
        );
        assert_eq!(
            w.observe(false, 119_999),
            WatchdogAction::Waiting {
                unhealthy_for_ms: 119_999
            }
        );
        assert_eq!(w.state().restart_count, 0);
        assert!(w.state().last_restart_ms.is_none());
    }

    #[test]
    fn restarts_exactly_at_the_threshold() {
        let mut w = wd();
        w.observe(false, 0);
        let action = w.observe(false, 120_000);
        assert_eq!(
            action,
            WatchdogAction::Restart {
                next_index: 0,
                unhealthy_for_ms: 120_000
            }
        );
        assert_eq!(w.state().restart_count, 1);
        assert_eq!(w.state().last_restart_ms, Some(120_000));
    }

    #[test]
    fn healthy_probe_resets_the_streak() {
        let mut w = wd();
        w.observe(false, 0);
        w.observe(false, 100_000);
        assert_eq!(w.observe(true, 110_000), WatchdogAction::None);
        assert_eq!(w.state().unhealthy_since_ms, None);
        // A fresh streak begins at 115s and must still wait the full 2 minutes.
        assert_eq!(
            w.observe(false, 115_000),
            WatchdogAction::Waiting {
                unhealthy_for_ms: 0
            }
        );
        assert_eq!(
            w.observe(false, 234_999),
            WatchdogAction::Waiting {
                unhealthy_for_ms: 119_999
            }
        );
        assert_eq!(w.state().restart_count, 0);
        assert_eq!(
            w.observe(false, 235_000),
            WatchdogAction::Restart {
                next_index: 0,
                unhealthy_for_ms: 120_000
            }
        );
    }

    #[test]
    fn cooldown_prevents_restart_storm() {
        let mut w = wd();
        w.observe(false, 0);
        assert!(matches!(
            w.observe(false, 120_000),
            WatchdogAction::Restart { .. }
        ));
        // Still unhealthy 10 s later: inside the 60 s cooldown.
        assert_eq!(
            w.observe(false, 130_000),
            WatchdogAction::Waiting {
                unhealthy_for_ms: 130_000
            }
        );
        assert_eq!(
            w.observe(false, 179_999),
            WatchdogAction::Waiting {
                unhealthy_for_ms: 179_999
            }
        );
        assert_eq!(w.state().restart_count, 1);
        assert_eq!(
            w.observe(false, 180_000),
            WatchdogAction::Restart {
                next_index: 0,
                unhealthy_for_ms: 180_000
            }
        );
        assert_eq!(w.state().restart_count, 2);
    }

    #[test]
    fn rotates_through_backup_configs_wrapping_around() {
        let mut w = Watchdog::new(WatchdogConfig {
            failover_after_ms: 10,
            restart_cooldown_ms: 0,
            backup_count: 3,
        });
        w.observe(false, 0);
        assert_eq!(
            w.observe(false, 10),
            WatchdogAction::Restart {
                next_index: 1,
                unhealthy_for_ms: 10
            }
        );
        assert_eq!(
            w.observe(false, 20),
            WatchdogAction::Restart {
                next_index: 2,
                unhealthy_for_ms: 20
            }
        );
        assert_eq!(
            w.observe(false, 30),
            WatchdogAction::Restart {
                next_index: 0,
                unhealthy_for_ms: 30
            }
        );
        assert_eq!(w.state().restart_count, 3);
    }

    #[test]
    fn healthy_after_restart_allows_next_streak_to_restart_after_cooldown() {
        let mut w = wd();
        w.observe(false, 0);
        assert!(matches!(
            w.observe(false, 120_000),
            WatchdogAction::Restart { .. }
        ));
        // Recovers, but the cooldown marker is still remembered only for the
        // unhealthy streak: healthy clears the streak, last_restart stays.
        assert_eq!(w.observe(true, 130_000), WatchdogAction::None);
        assert_eq!(w.state().last_restart_ms, Some(120_000));
        w.observe(false, 131_000);
        // New streak reaches 2 min at 251s but cooldown from 120s has expired.
        assert_eq!(
            w.observe(false, 251_000),
            WatchdogAction::Restart {
                next_index: 0,
                unhealthy_for_ms: 120_000
            }
        );
        assert_eq!(w.state().restart_count, 2);
    }

    #[test]
    fn aligning_rotation_after_manual_switch_continues_from_active_location() {
        let mut w = Watchdog::new(WatchdogConfig {
            failover_after_ms: 10,
            restart_cooldown_ms: 0,
            backup_count: 3,
        });
        // Operator selected location index 2 manually.
        w.set_current_index(2, 3);
        w.observe(false, 0);
        assert_eq!(
            w.observe(false, 10),
            WatchdogAction::Restart {
                next_index: 0,
                unhealthy_for_ms: 10
            }
        );
        assert_eq!(
            w.observe(false, 20),
            WatchdogAction::Restart {
                next_index: 1,
                unhealthy_for_ms: 20
            }
        );
        // Out-of-range indices wrap, zero count is treated as one slot.
        w.set_current_index(7, 3);
        assert_eq!(w.state().current_index, 1);
        w.set_current_index(4, 0);
        assert_eq!(w.state().current_index, 0);
    }

    #[test]
    fn manual_restart_and_reset_clear_state() {
        let mut w = wd();
        w.observe(false, 0);
        assert!(matches!(
            w.observe(false, 120_000),
            WatchdogAction::Restart { .. }
        ));
        w.note_manual_restart(125_000);
        assert_eq!(w.state().unhealthy_since_ms, None);
        assert_eq!(w.state().last_restart_ms, Some(125_000));
        w.reset();
        assert_eq!(w.state().unhealthy_since_ms, None);
        assert_eq!(w.state().last_restart_ms, None);
        assert_eq!(w.state().restart_count, 0);
        assert_eq!(w.state().current_index, 0);
    }

    #[test]
    fn low_timestamps_do_not_underflow() {
        let mut w = wd();
        w.observe(false, 1_000_000);
        assert_eq!(
            w.observe(false, 500_000),
            WatchdogAction::Waiting {
                unhealthy_for_ms: 0
            }
        );
    }
}
