//! The `logging` section of the Core, Periphery and km configs: the
//! config types of `mogh_logger`, and Komodo's own side of them
//! ([LOG_APP]). A binary installs its logger with
//! `mogh_logger::init(config.logging.with_app(LOG_APP))`.

pub use mogh_logger::{LogApp, LogLevel, StdioLogMode};

/// The logging config (`[logging]` / `[cli_logging]`). Fields left out
/// of the config get their defaults; the OpenTelemetry service and
/// scope names default to empty, which exports as "Komodo"
/// ([LOG_APP]'s name). Periphery's service name defaults to
/// "Periphery" instead (set when its config sets none, or a blank
/// one), so its traces are told apart from Core's. The config's
/// `Debug` redacts the credentials of `otlp_endpoint`, see
/// [sanitized].
pub type LogConfig = mogh_logger::LoggingConfig;

/// What Komodo's binaries log, next to the operator's [LogConfig].
pub const LOG_APP: LogApp<'static> = LogApp {
  name: "Komodo",
  // The Komodo release (the client is versioned with it).
  version: Some(env!("CARGO_PKG_VERSION")),
  // Everything else is filtered out: every library which logs in
  // Komodo's processes is listed.
  targets: &[
    "km",
    "core",
    "periphery",
    "database",
    // The Core - Periphery connection's login failures.
    "transport",
    // km's retried polls of an execution.
    "komodo_client",
    // The application loader the binaries embed (mogh_config's
    // `cicada` feature): its refreshes, refusals and the reason of an
    // exit on change, and its device's link, key rotation and
    // recovery key warnings.
    "cicada_loader",
    "cicada_client",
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

#[cfg(test)]
mod tests {
  use super::*;

  /// Only the targets are logged: the libraries which log in
  /// Komodo's processes (Core, Periphery, km) are all among them, the
  /// loader embedded through mogh_config's `cicada` feature included.
  #[test]
  fn the_libraries_which_log_are_targets() {
    for target in [
      "km",
      "core",
      "periphery",
      "database",
      "transport",
      "komodo_client",
      "cicada_loader",
      "cicada_client",
      "mogh_pki",
      "mogh_server",
      "mogh_auth_server",
      "mogh_supporter",
      "mogh_error",
      "mogh_request_ip",
    ] {
      assert!(LOG_APP.targets.contains(&target), "{target}");
    }
  }
}
