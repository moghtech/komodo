use std::path::Path;

use anyhow::Context;
use colored::Colorize;
use database::encryption::{decode_key, encode_key, key_id};
use komodo_client::entities::config::cli::args::EncryptionKeyCommand;
use mogh_encryption::Key;

pub fn handle(command: &EncryptionKeyCommand) -> anyhow::Result<()> {
  match command {
    EncryptionKeyCommand::Generate { out } => {
      let key =
        Key::try_generate().context("Failed to generate key")?;
      let id = key_id(&key);
      match out {
        Some(path) => {
          if path.exists() {
            return Err(anyhow::anyhow!(
              "{path:?} already exists, refusing to overwrite it"
            ));
          }
          mogh_secret_file::write(path, encode_key(&key).as_bytes())
            .with_context(|| {
              format!("Failed to write key to {path:?}")
            })?;
          println!(
            "{}: Wrote encryption key to {path:?} (id {id})",
            "INFO".green()
          );
        }
        None => {
          println!("{}", encode_key(&key).as_str());
          eprintln!("{}: key id {id}", "INFO".green());
        }
      }
    }
    EncryptionKeyCommand::Id { key } => {
      let key = match key.strip_prefix("file:") {
        Some(path) => {
          let path = Path::new(path.trim());
          let contents = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read {path:?}"))?;
          decode_key(&contents)
            .with_context(|| format!("Invalid key in {path:?}"))?
        }
        None => decode_key(key)?,
      };
      println!("{}", key_id(&key));
    }
  }
  Ok(())
}
