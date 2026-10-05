use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogConfig {
  /// The logging level. default: info
  #[serde(default)]
  pub level: LogLevel,

  /// Controls logging to stdout / stderr
  #[serde(default)]
  pub stdio: StdioLogMode,

  /// Use tracing-subscriber's pretty logging output option.
  #[serde(default)]
  pub pretty: bool,

  /// Including information about the log location (ie the function which produced the log).
  /// Tracing refers to this as the 'target'. (default: false)
  #[serde(default = "default_location")]
  pub location: bool,

  /// Logs use ansi colors for readability. (default: true)
  #[serde(default = "default_ansi")]
  pub ansi: bool,

  /// Logs include timestamps. (default: true)
  #[serde(default = "default_timestamps")]
  pub timestamps: bool,

  /// Enable opentelemetry exporting to this OTLP/HTTP (protobuf)
  /// traces url, eg. `http://localhost:4318/v1/traces`. A url without
  /// a path gets the standard `/v1/traces` appended. gRPC (port 4317)
  /// is not supported. Empty disables exporting.
  #[serde(default)]
  pub otlp_endpoint: String,

  #[serde(default = "default_opentelemetry_service_name")]
  pub opentelemetry_service_name: String,

  #[serde(default = "default_opentelemetry_scope_name")]
  pub opentelemetry_scope_name: String,
}

fn default_opentelemetry_service_name() -> String {
  String::from("Komodo")
}

fn default_opentelemetry_scope_name() -> String {
  String::from("Komodo")
}

fn default_location() -> bool {
  false
}

fn default_ansi() -> bool {
  true
}

fn default_timestamps() -> bool {
  true
}

impl Default for LogConfig {
  fn default() -> Self {
    Self {
      level: Default::default(),
      stdio: Default::default(),
      pretty: Default::default(),
      location: default_location(),
      ansi: default_ansi(),
      timestamps: default_timestamps(),
      otlp_endpoint: Default::default(),
      opentelemetry_service_name: default_opentelemetry_service_name(
      ),
      opentelemetry_scope_name: default_opentelemetry_scope_name(),
    }
  }
}

fn default_log_config() -> &'static LogConfig {
  static DEFAULT_LOG_CONFIG: OnceLock<LogConfig> = OnceLock::new();
  DEFAULT_LOG_CONFIG.get_or_init(Default::default)
}

impl LogConfig {
  pub fn is_default(&self) -> bool {
    self == default_log_config()
  }
}

#[derive(
  Debug,
  Clone,
  Copy,
  Default,
  PartialEq,
  Eq,
  Hash,
  Serialize,
  Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
  Trace,
  Debug,
  #[default]
  Info,
  Warn,
  Error,
}

impl From<LogLevel> for tracing::Level {
  fn from(value: LogLevel) -> Self {
    match value {
      LogLevel::Trace => tracing::Level::TRACE,
      LogLevel::Debug => tracing::Level::DEBUG,
      LogLevel::Info => tracing::Level::INFO,
      LogLevel::Warn => tracing::Level::WARN,
      LogLevel::Error => tracing::Level::ERROR,
    }
  }
}

impl From<tracing::Level> for LogLevel {
  fn from(value: tracing::Level) -> Self {
    match value.as_str() {
      "trace" => LogLevel::Trace,
      "debug" => LogLevel::Debug,
      "info" => LogLevel::Info,
      "warn" => LogLevel::Warn,
      "error" => LogLevel::Error,
      _ => LogLevel::Info,
    }
  }
}

#[derive(
  Debug,
  Clone,
  Copy,
  Default,
  PartialEq,
  Eq,
  Hash,
  Serialize,
  Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum StdioLogMode {
  #[default]
  Standard,
  Json,
  None,
}

#[cfg(feature = "logger")]
impl mogh_logger::LogConfig for &LogConfig {
  fn targets(&self) -> &[String] {
    use std::sync::LazyLock;

    static TARGETS: LazyLock<Vec<String>> = LazyLock::new(|| {
      [
        "km",
        "core",
        "periphery",
        "database",
        "mogh_pki",
        "mogh_server",
        "mogh_auth_server",
        "mogh_supporter",
      ]
      .into_iter()
      .map(str::to_string)
      .collect()
    });
    &TARGETS
  }

  fn level(&self) -> tracing::Level {
    self.level.into()
  }
  fn location(&self) -> bool {
    self.location
  }
  fn ansi(&self) -> bool {
    self.ansi
  }
  fn timestamps(&self) -> bool {
    self.timestamps
  }
  fn opentelemetry_scope_name(&self) -> String {
    self.opentelemetry_scope_name.clone()
  }
  fn opentelemetry_service_name(&self) -> String {
    self.opentelemetry_service_name.clone()
  }
  /// The Komodo release (the client is versioned with it).
  fn opentelemetry_service_version(&self) -> Option<String> {
    Some(env!("CARGO_PKG_VERSION").into())
  }
  fn otlp_endpoint(&self) -> &str {
    &self.otlp_endpoint
  }
  fn pretty(&self) -> bool {
    self.pretty
  }
  fn stdio(&self) -> mogh_logger::StdioLogMode {
    match self.stdio {
      StdioLogMode::Standard => mogh_logger::StdioLogMode::Standard,
      StdioLogMode::Json => mogh_logger::StdioLogMode::Json,
      StdioLogMode::None => mogh_logger::StdioLogMode::None,
    }
  }
}
