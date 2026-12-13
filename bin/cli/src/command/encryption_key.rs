use anyhow::{Context, anyhow};
use colored::Colorize;
use database::encryption::key_id;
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
          // A new file, never over anything at the path, whatever
          // creates it meanwhile.
          mogh_secret_file::write_new(
            path,
            key.to_base64url().as_bytes(),
          )
          .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
              anyhow!(
                "{path:?} already exists, refusing to overwrite it"
              )
            } else {
              anyhow::Error::from(e)
                .context(format!("Failed to write key to {path:?}"))
            }
          })?;
          println!(
            "{}: Wrote encryption key to {path:?} (id {id})",
            "INFO".green()
          );
        }
        None => {
          println!("{}", key.to_base64url().as_str());
          eprintln!("{}: key id {id}", "INFO".green());
        }
      }
    }
    EncryptionKeyCommand::Id { key: source } => {
      let key = match source.strip_prefix("file:").map(str::trim) {
        // Read into a buffer which is wiped, errors name the path.
        Some(path) if !path.is_empty() => Key::read_file(path)?,
        _ => {
          let encoded =
            zeroize::Zeroizing::new(crate::secret::read_secret(
              source,
              "encryption key",
              false,
            )?);
          Key::decode(&encoded).context("Invalid encryption key")?
        }
      };
      println!("{}", key_id(&key));
    }
  }
  Ok(())
}
