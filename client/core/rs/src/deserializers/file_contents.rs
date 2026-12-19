use serde::{Deserializer, de::Visitor};

use crate::entities::is_encrypted_value;

/// Using this ensures the file contents end with trailing '\n'.
/// A value stored encrypted is left as it is, to be decrypted
/// after reading.
pub fn file_contents_deserializer<'de, D>(
  deserializer: D,
) -> Result<String, D::Error>
where
  D: Deserializer<'de>,
{
  deserializer.deserialize_any(FileContentsVisitor)
}

/// Using this ensures the file contents end with trailing '\n'
pub fn option_file_contents_deserializer<'de, D>(
  deserializer: D,
) -> Result<Option<String>, D::Error>
where
  D: Deserializer<'de>,
{
  deserializer.deserialize_any(OptionFileContentsVisitor)
}

struct FileContentsVisitor;

impl Visitor<'_> for FileContentsVisitor {
  type Value = String;

  fn expecting(
    &self,
    formatter: &mut std::fmt::Formatter,
  ) -> std::fmt::Result {
    write!(formatter, "string")
  }

  fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
  where
    E: serde::de::Error,
  {
    if is_encrypted_value(v) {
      return Ok(v.to_string());
    }
    let out = v.trim_end().to_string();
    if out.is_empty() {
      Ok(out)
    } else {
      Ok(out + "\n")
    }
  }
}

struct OptionFileContentsVisitor;

impl Visitor<'_> for OptionFileContentsVisitor {
  type Value = Option<String>;

  fn expecting(
    &self,
    formatter: &mut std::fmt::Formatter,
  ) -> std::fmt::Result {
    write!(formatter, "null or string")
  }

  fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
  where
    E: serde::de::Error,
  {
    FileContentsVisitor.visit_str(v).map(Some)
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
    #[serde(deserialize_with = "super::file_contents_deserializer")]
    file_contents: String,
    #[serde(
      default,
      deserialize_with = "super::option_file_contents_deserializer"
    )]
    dockerfile: Option<String>,
  }

  #[test]
  fn contents_end_with_a_line_break() {
    let fields =
      serde_json::from_value::<Fields>(serde_json::json!({
        "file_contents": "services: {}  \n\n",
        "dockerfile": "FROM scratch",
      }))
      .unwrap();
    assert_eq!(fields.file_contents, "services: {}\n");
    assert_eq!(fields.dockerfile.as_deref(), Some("FROM scratch\n"));
    let fields =
      serde_json::from_value::<Fields>(serde_json::json!({
        "file_contents": "  ",
        "dockerfile": null,
      }))
      .unwrap();
    assert_eq!(fields.file_contents, "");
    assert_eq!(fields.dockerfile, None);
  }

  /// A value stored encrypted is left as it is.
  #[test]
  fn encrypted_values_are_left_as_they_are() {
    let sealed =
      "enc:v1:0123456789abcdef:abc:$xchacha20poly1305$xyz=";
    let fields =
      serde_json::from_value::<Fields>(serde_json::json!({
        "file_contents": sealed,
        "dockerfile": sealed,
      }))
      .unwrap();
    assert_eq!(fields.file_contents, sealed);
    assert_eq!(fields.dockerfile.as_deref(), Some(sealed));
  }
}
