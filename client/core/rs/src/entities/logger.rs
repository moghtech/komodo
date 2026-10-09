//! The `logging` section of the Core, Periphery and km configs: the
//! config types of `mogh_logger`, and Komodo's own side of them
//! ([LOG_APP]). A binary installs its logger with
//! `mogh_logger::init(config.logging.with_app(LOG_APP))`.

pub use mogh_logger::{LogApp, LogLevel, StdioLogMode};

/// The logging config (`[logging]` / `[cli_logging]`). Fields left out
/// of the config get their defaults; the OpenTelemetry service and
/// scope names default to empty, which exports as "Komodo"
/// ([LOG_APP]'s name). Its `Debug` redacts the credentials of
/// `otlp_endpoint`, see [sanitized].
pub type LogConfig = mogh_logger::LoggingConfig;

/// What Komodo's binaries log, next to the operator's [LogConfig].
pub const LOG_APP: LogApp<'static> = LogApp {
  name: "Komodo",
  // The Komodo release (the client is versioned with it).
  version: Some(env!("CARGO_PKG_VERSION")),
  // Everything else is filtered out.
  targets: &[
    "km",
    "core",
    "periphery",
    "database",
    "mogh_pki",
    "mogh_server",
    "mogh_auth_server",
    "mogh_supporter",
    // The server errors whose details are hidden from clients
    // (mogh_error's `hide_server_error_details`).
    "mogh_error",
    // A request with forwarding headers from a peer which is not a
    // trusted proxy (the `trusted_proxies` which misses the proxy).
    "mogh_request_ip",
  ],
};

/// The config for the startup log and `km config`: the
/// `otlp_endpoint` without the credentials of its userinfo
/// (`https://user:token@collector`, the way to authenticate to a
/// collector such as Grafana Cloud's) or its query
/// (`mogh_logger::redact_url_credentials`).
pub fn sanitized(config: &LogConfig) -> LogConfig {
  LogConfig {
    otlp_endpoint: mogh_logger::redact_url_credentials(
      &config.otlp_endpoint,
    ),
    ..config.clone()
  }
}
