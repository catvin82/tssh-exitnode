//! Persistent daemon state and the pure transitions applied to it.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Lifecycle phase of a supervised tunnel/child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelPhase {
    /// Process not started yet.
    Stopped,
    /// Process spawned, waiting for the interface/handshake.
    Starting,
    /// Interface is healthy.
    Up,
    /// Interface exists but the health probe is failing.
    Degraded,
    /// Interface down / process exited.
    Down,
    /// A restart is in progress.
    Restarting,
}

impl TunnelPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            TunnelPhase::Stopped => "stopped",
            TunnelPhase::Starting => "starting",
            TunnelPhase::Up => "up",
            TunnelPhase::Degraded => "degraded",
            TunnelPhase::Down => "down",
            TunnelPhase::Restarting => "restarting",
        }
    }

    /// Whether the tunnel is fully healthy and may carry exit-node traffic.
    ///
    /// `Degraded` (interface present but no fresh WireGuard handshake) is not
    /// usable: the kill switch must treat it like down until a restart or a
    /// fresh handshake brings it back to `Up`.
    pub fn is_usable(&self) -> bool {
        matches!(self, TunnelPhase::Up)
    }
}

/// User-facing egress toggle, persisted across restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressMode {
    /// Tunnel should be up and exit-node traffic leaves through it.
    #[default]
    On,
    /// Tunnel is deliberately stopped; kill switch decides what clients get.
    Off,
}

impl EgressMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            EgressMode::On => "on",
            EgressMode::Off => "off",
        }
    }

    pub fn toggled(&self) -> EgressMode {
        match self {
            EgressMode::On => EgressMode::Off,
            EgressMode::Off => EgressMode::On,
        }
    }
}

/// One cached WireGuard location config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    /// Stable slug, also the file stem under `configs/`.
    pub id: String,
    /// Human-readable location name.
    pub name: String,
    /// Optional country code or region label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Complete `wg-quick` INI text for this peer.
    pub config: String,
}

impl Location {
    /// File name under `configs/`.
    pub fn file_name(&self) -> String {
        format!("{}.conf", self.id)
    }
}

/// Everything persisted to `state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedState {
    #[serde(default = "default_version")]
    pub version: u32,
    /// Egress toggle (defaults to On for a fresh install).
    #[serde(default)]
    pub egress: EgressMode,
    /// Last successfully active location id.
    #[serde(default)]
    pub location: Option<String>,
    /// Ordered list of available locations (mirrors `configs/`).
    #[serde(default)]
    pub locations: Vec<String>,
    /// Set while a bypass warning banner should be shown.
    #[serde(default)]
    pub bypass_warning: bool,
    /// Unix timestamp (seconds) of the last persisted change.
    #[serde(default)]
    pub updated_at: u64,
}

fn default_version() -> u32 {
    1
}

impl Default for PersistedState {
    fn default() -> Self {
        PersistedState {
            version: default_version(),
            egress: EgressMode::On,
            location: None,
            locations: Vec::new(),
            bypass_warning: false,
            updated_at: 0,
        }
    }
}

/// Errors returned when an operation is not allowed in the current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionError {
    UnknownLocation(String),
    NoLocations,
}

impl std::fmt::Display for TransitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransitionError::UnknownLocation(id) => write!(f, "unknown location: {id}"),
            TransitionError::NoLocations => write!(f, "no location configs are cached yet"),
        }
    }
}

impl std::error::Error for TransitionError {}

impl PersistedState {
    /// Toggle egress on/off and return the new mode.
    pub fn toggle_egress(&mut self) -> EgressMode {
        self.egress = self.egress.toggled();
        self.egress
    }

    /// Explicitly set the egress mode.
    pub fn set_egress(&mut self, mode: EgressMode) {
        self.egress = mode;
    }

    /// Select a location by id. Fails if it is not in the known list.
    pub fn select_location(&mut self, id: &str) -> Result<(), TransitionError> {
        if !self.locations.iter().any(|l| l == id) {
            return Err(TransitionError::UnknownLocation(id.to_string()));
        }
        self.location = Some(id.to_string());
        Ok(())
    }

    /// Register the complete location list, keeping the current selection if
    /// it is still present, otherwise falling back to the first entry.
    pub fn set_locations(&mut self, mut ids: Vec<String>) {
        ids.sort();
        ids.dedup();
        if self
            .location
            .as_deref()
            .map(|c| !ids.iter().any(|x| x == c))
            .unwrap_or(true)
        {
            self.location = ids.first().cloned();
        }
        self.locations = ids;
    }

    /// The location that should be active next, if any.
    pub fn active_location(&self) -> Option<&str> {
        self.location
            .as_deref()
            .filter(|id| self.locations.iter().any(|l| l == id))
    }
}

/// File-backed state store with atomic replacement writes.
#[derive(Debug, Clone)]
pub struct StateStore {
    path: PathBuf,
}

impl StateStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        StateStore { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load the state, returning the default state when the file is missing.
    /// A corrupt file is an error (never silently overwrite user state).
    pub fn load(&self) -> Result<PersistedState, io::Error> {
        match fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("state.json: {e}"))
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(PersistedState::default()),
            Err(e) => Err(e),
        }
    }

    /// Persist the state atomically (write temp file in same directory, rename).
    pub fn save(&self, state: &PersistedState) -> Result<(), io::Error> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(state)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_state_is_egress_on_and_fresh() {
        let s = PersistedState::default();
        assert_eq!(s.egress, EgressMode::On);
        assert_eq!(s.version, 1);
        assert_eq!(s.location, None);
        assert!(s.locations.is_empty());
        assert!(!s.bypass_warning);
    }

    #[test]
    fn toggle_round_trips_and_mode_strings() {
        let mut s = PersistedState::default();
        assert_eq!(s.toggle_egress(), EgressMode::Off);
        assert_eq!(s.egress.as_str(), "off");
        assert_eq!(s.toggle_egress(), EgressMode::On);
        assert_eq!(EgressMode::On.as_str(), "on");
        s.set_egress(EgressMode::Off);
        assert_eq!(s.egress, EgressMode::Off);
    }

    #[test]
    fn selecting_location_requires_it_to_be_known() {
        let mut s = PersistedState::default();
        assert_eq!(
            s.select_location("tokyo"),
            Err(TransitionError::UnknownLocation("tokyo".into()))
        );
        s.set_locations(vec!["tokyo".into(), "osaka".into()]);
        assert_eq!(s.active_location(), Some("osaka"));
        s.select_location("tokyo").unwrap();
        assert_eq!(s.active_location(), Some("tokyo"));
    }

    #[test]
    fn set_locations_sorts_dedupes_and_repairs_dangling_selection() {
        let mut s = PersistedState::default();
        s.set_locations(vec!["z".into(), "a".into(), "z".into()]);
        assert_eq!(s.locations, vec!["a".to_string(), "z".to_string()]);
        assert_eq!(s.active_location(), Some("a"));
        s.select_location("z").unwrap();
        s.set_locations(vec!["a".into(), "b".into()]);
        assert_eq!(
            s.active_location(),
            Some("a"),
            "missing selection falls back to first"
        );
        s.set_locations(vec![]);
        assert_eq!(s.location, None);
        assert_eq!(s.active_location(), None);
    }

    #[test]
    fn active_location_ignores_stale_selection() {
        let s = PersistedState {
            location: Some("ghost".into()),
            locations: vec!["a".into()],
            ..Default::default()
        };
        assert_eq!(s.active_location(), None);
    }

    #[test]
    fn tunnel_phase_flags() {
        assert!(TunnelPhase::Up.is_usable());
        assert!(!TunnelPhase::Degraded.is_usable());
        assert!(!TunnelPhase::Down.is_usable());
        assert!(!TunnelPhase::Starting.is_usable());
        assert!(!TunnelPhase::Restarting.is_usable());
        assert_eq!(TunnelPhase::Restarting.as_str(), "restarting");
        assert_eq!(EgressMode::default(), EgressMode::On);
    }

    #[test]
    fn state_store_roundtrip_and_missing_file_default() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().join("nested").join("state.json"));
        let mut s = store.load().unwrap();
        assert_eq!(s, PersistedState::default());
        s.set_locations(vec!["tokyo".into(), "osaka".into()]);
        s.select_location("tokyo").unwrap();
        s.toggle_egress();
        s.updated_at = 42;
        store.save(&s).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded, s);
        // No stray temp file left behind.
        let entries: Vec<_> = fs::read_dir(dir.path().join("nested"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn corrupt_state_is_reported_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, "{ not json").unwrap();
        let store = StateStore::new(&path);
        assert!(store.load().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn state_json_uses_snake_case_and_optional_fields_default() {
        let s: PersistedState =
            serde_json::from_str(r#"{"egress":"off","location":"tokyo"}"#).unwrap();
        assert_eq!(s.egress, EgressMode::Off);
        assert_eq!(s.location.as_deref(), Some("tokyo"));
        assert_eq!(s.version, 1);
        assert!(s.locations.is_empty());
        let out = serde_json::to_string(&s).unwrap();
        assert!(out.contains("\"egress\":\"off\""));
    }
}
