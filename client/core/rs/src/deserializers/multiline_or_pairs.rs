//! Fields which hold a multiline string of `key = value` (or
//! `key: value`) lines, and held a list of pairs before: both forms
//! are read, the list as the lines it stands for.

use std::marker::PhantomData;

use serde::{
  Deserialize, Deserializer,
  de::{DeserializeOwned, Visitor, value::SeqAccessDeserializer},
};

use crate::entities::{
  EnvironmentVar,
  deployment::{Conversion, TerminationSignalLabel},
  is_encrypted_value,
};

/// Deserializes environment variables: a string,
/// or the legacy list of [EnvironmentVar].
pub fn env_vars_deserializer<'de, D>(
  deserializer: D,
) -> Result<String, D::Error>
where
  D: Deserializer<'de>,
{
  multiline_or_pairs::<D, EnvVarLines>(deserializer)
}

/// [env_vars_deserializer] for an optional field.
pub fn option_env_vars_deserializer<'de, D>(
  deserializer: D,
) -> Result<Option<String>, D::Error>
where
  D: Deserializer<'de>,
{
  option_multiline_or_pairs::<D, EnvVarLines>(deserializer)
}

/// Deserializes labels: a string, or the legacy list of
/// [EnvironmentVar] (`variable: value`).
pub fn labels_deserializer<'de, D>(
  deserializer: D,
) -> Result<String, D::Error>
where
  D: Deserializer<'de>,
{
  multiline_or_pairs::<D, LabelLines>(deserializer)
}

/// [labels_deserializer] for an optional field.
pub fn option_labels_deserializer<'de, D>(
  deserializer: D,
) -> Result<Option<String>, D::Error>
where
  D: Deserializer<'de>,
{
  option_multiline_or_pairs::<D, LabelLines>(deserializer)
}

/// Deserializes port / volume conversions: a string,
/// or the legacy list of [Conversion].
pub fn conversions_deserializer<'de, D>(
  deserializer: D,
) -> Result<String, D::Error>
where
  D: Deserializer<'de>,
{
  multiline_or_pairs::<D, ConversionLines>(deserializer)
}

/// [conversions_deserializer] for an optional field.
pub fn option_conversions_deserializer<'de, D>(
  deserializer: D,
) -> Result<Option<String>, D::Error>
where
  D: Deserializer<'de>,
{
  option_multiline_or_pairs::<D, ConversionLines>(deserializer)
}

/// Deserializes termination signal labels: a string,
/// or the legacy list of [TerminationSignalLabel].
pub fn term_labels_deserializer<'de, D>(
  deserializer: D,
) -> Result<String, D::Error>
where
  D: Deserializer<'de>,
{
  multiline_or_pairs::<D, TermSignalLabelLines>(deserializer)
}

/// [term_labels_deserializer] for an optional field.
pub fn option_term_labels_deserializer<'de, D>(
  deserializer: D,
) -> Result<Option<String>, D::Error>
where
  D: Deserializer<'de>,
{
  option_multiline_or_pairs::<D, TermSignalLabelLines>(deserializer)
}

/// How the pairs of a legacy list read as lines.
trait PairLines {
  type Pair: DeserializeOwned;
  /// The pair type, for the error message.
  const NAME: &'static str;
  /// The line of a pair in the string form.
  fn line(pair: &Self::Pair) -> String;
}

struct EnvVarLines;

impl PairLines for EnvVarLines {
  type Pair = EnvironmentVar;
  const NAME: &'static str = "EnvironmentVar";
  fn line(
    EnvironmentVar { variable, value }: &EnvironmentVar,
  ) -> String {
    format!("  {variable} = {value}")
  }
}

struct LabelLines;

impl PairLines for LabelLines {
  type Pair = EnvironmentVar;
  const NAME: &'static str = "EnvironmentVar";
  fn line(
    EnvironmentVar { variable, value }: &EnvironmentVar,
  ) -> String {
    format!("  {variable}: {value}")
  }
}

struct ConversionLines;

impl PairLines for ConversionLines {
  type Pair = Conversion;
  const NAME: &'static str = "Conversion";
  fn line(Conversion { local, container }: &Conversion) -> String {
    format!("  {local}: {container}")
  }
}

struct TermSignalLabelLines;

impl PairLines for TermSignalLabelLines {
  type Pair = TerminationSignalLabel;
  const NAME: &'static str = "TerminationSignalLabel";
  fn line(
    TerminationSignalLabel { signal, label }: &TerminationSignalLabel,
  ) -> String {
    format!("  {signal}: {label}")
  }
}

fn multiline_or_pairs<'de, D, L>(
  deserializer: D,
) -> Result<String, D::Error>
where
  D: Deserializer<'de>,
  L: PairLines,
{
  deserializer.deserialize_any(MultilineOrPairs::<L>(PhantomData))
}

fn option_multiline_or_pairs<'de, D, L>(
  deserializer: D,
) -> Result<Option<String>, D::Error>
where
  D: Deserializer<'de>,
  L: PairLines,
{
  deserializer
    .deserialize_any(OptionMultilineOrPairs::<L>(PhantomData))
}

struct MultilineOrPairs<L>(PhantomData<L>);

impl<'de, L: PairLines> Visitor<'de> for MultilineOrPairs<L> {
  type Value = String;

  fn expecting(
    &self,
    formatter: &mut std::fmt::Formatter,
  ) -> std::fmt::Result {
    write!(formatter, "string or Vec<{}>", L::NAME)
  }

  /// The string, ending with a line break. A value stored
  /// encrypted is left as it is, to be decrypted after reading.
  fn visit_string<E>(self, out: String) -> Result<Self::Value, E>
  where
    E: serde::de::Error,
  {
    if out.is_empty()
      || out.ends_with('\n')
      || is_encrypted_value(&out)
    {
      Ok(out)
    } else {
      Ok(out + "\n")
    }
  }

  fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
  where
    E: serde::de::Error,
  {
    self.visit_string(v.to_string())
  }

  fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
  where
    A: serde::de::SeqAccess<'de>,
  {
    let lines =
      Vec::<L::Pair>::deserialize(SeqAccessDeserializer::new(seq))?
        .iter()
        .map(L::line)
        .collect::<Vec<_>>()
        .join("\n");
    let extra = if lines.is_empty() { "" } else { "\n" };
    Ok(lines + extra)
  }
}

struct OptionMultilineOrPairs<L>(PhantomData<L>);

impl<'de, L: PairLines> Visitor<'de> for OptionMultilineOrPairs<L> {
  type Value = Option<String>;

  fn expecting(
    &self,
    formatter: &mut std::fmt::Formatter,
  ) -> std::fmt::Result {
    write!(formatter, "null or string or Vec<{}>", L::NAME)
  }

  fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
  where
    E: serde::de::Error,
  {
    MultilineOrPairs::<L>(PhantomData).visit_string(v).map(Some)
  }

  fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
  where
    E: serde::de::Error,
  {
    MultilineOrPairs::<L>(PhantomData).visit_str(v).map(Some)
  }

  fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
  where
    A: serde::de::SeqAccess<'de>,
  {
    MultilineOrPairs::<L>(PhantomData).visit_seq(seq).map(Some)
  }

  fn visit_none<E>(self) -> Result<Self::Value, E>
  where
    E: serde::de::Error,
  {
    Ok(None)
  }

  fn visit_unit<E>(self) -> Result<Self::Value, E>
  where
    E: serde::de::Error,
  {
    Ok(None)
  }
}

#[cfg(test)]
mod tests {
  use serde::Deserialize;

  #[derive(Deserialize)]
  struct Fields {
    #[serde(deserialize_with = "super::env_vars_deserializer")]
    environment: String,
    #[serde(deserialize_with = "super::labels_deserializer")]
    labels: String,
    #[serde(deserialize_with = "super::conversions_deserializer")]
    ports: String,
    #[serde(
      default,
      deserialize_with = "super::option_term_labels_deserializer"
    )]
    term_signal_labels: Option<String>,
  }

  #[test]
  fn strings_and_legacy_pairs_read_as_lines() {
    let fields = serde_json::from_value::<Fields>(serde_json::json!({
      "environment": [
        { "variable": "A", "value": "1" },
        { "variable": "B", "value": "2" },
      ],
      "labels": [{ "variable": "team", "value": "core" }],
      "ports": "8080:80",
      "term_signal_labels": [{ "signal": "SIGTERM", "label": "stop" }],
    }))
    .unwrap();
    assert_eq!(fields.environment, "  A = 1\n  B = 2\n");
    assert_eq!(fields.labels, "  team: core\n");
    // A string gets its last line break.
    assert_eq!(fields.ports, "8080:80\n");
    assert_eq!(
      fields.term_signal_labels.as_deref(),
      Some("  SIGTERM: stop\n")
    );
    let fields =
      serde_json::from_value::<Fields>(serde_json::json!({
        "environment": "",
        "labels": [],
        "ports": "8080:80\n",
        "term_signal_labels": null,
      }))
      .unwrap();
    assert_eq!(fields.environment, "");
    assert_eq!(fields.labels, "");
    assert_eq!(fields.ports, "8080:80\n");
    assert_eq!(fields.term_signal_labels, None);
    // A value stored encrypted is left as it is.
    let sealed = "enc:v1:0123456789abcdef:abc:$xchacha20poly1305$xyz";
    let fields =
      serde_json::from_value::<Fields>(serde_json::json!({
        "environment": sealed,
        "labels": sealed,
        "ports": sealed,
        "term_signal_labels": sealed,
      }))
      .unwrap();
    assert_eq!(fields.environment, sealed);
    assert_eq!(fields.labels, sealed);
    assert_eq!(fields.ports, sealed);
    assert_eq!(fields.term_signal_labels.as_deref(), Some(sealed));
    let e = serde_json::from_value::<Fields>(serde_json::json!({
      "environment": 1, "labels": "", "ports": "",
    }))
    .err()
    .unwrap()
    .to_string();
    assert!(e.contains("string or Vec<EnvironmentVar>"), "{e}");
  }
}
