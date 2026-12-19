//! JSON-lines structured logging setup.

use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::fmt;

/// Install the global JSON-lines subscriber writing to stdout.
pub fn init() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("tsshd=info,tsshd_core=info,info"));
    let _ = fmt()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_span_list(false)
        .with_target(true)
        .with_env_filter(filter)
        .try_init();
}
