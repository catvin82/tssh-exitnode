//! Pure, side-effect-free logic for `tsshd`.
//!
//! Everything in this crate is deterministic and unit-testable without root,
//! without network access and without spawning processes. The daemon crate
//! turns the computed values into files, child processes and firewall calls.

pub mod config;
pub mod firewall;
pub mod state;
pub mod watchdog;

pub use config::{parse_bool, Config, ConfigError};
pub use firewall::{iptables_rules, Ruleset, EXT_IFACE_PLACEHOLDER};
pub use state::{EgressMode, Location, PersistedState, StateStore, TunnelPhase};
pub use watchdog::{Watchdog, WatchdogAction, WatchdogConfig};
