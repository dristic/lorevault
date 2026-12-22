//! The private key that signs LoreVault's tokens.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use anyhow::Context;

/// The default location, inside the directory that Docker users keep in a volume.
const DEFAULT_PATH: &str = "data/jwt_private.pem";
/// The default before keys were generated. Still used if there's a key there, so
/// that upgrading doesn't sign everyone out.
const OLD_DEFAULT_PATH: &str = "config/jwt_private.pem";

/// Reads the key at `path`, creating one first if there's nothing there.
pub fn load_or_create(path: &str) -> anyhow::Result<Vec<u8>> {
    let mut path = Path::new(path);
    if path == Path::new(DEFAULT_PATH) && !path.exists() && Path::new(OLD_DEFAULT_PATH).exists() {
        path = Path::new(OLD_DEFAULT_PATH);
    }
    if !path.exists() {
        create(path).with_context(|| format!("creating signing key {}", path.display()))?;
        tracing::warn!(
            path = %path.display(),
            "no signing key found, so a new one was created. Keep this file: \
             without it, everyone is signed out"
        );
    }
    fs::read(path).with_context(|| format!("reading signing key {}", path.display()))
}

fn create(path: &Path) -> anyhow::Result<()> {
    let pem = lv_auth::jwt::generate_private_key_pem()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(pem.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_a_usable_private_key_once() {
        let dir = std::env::temp_dir().join(format!("lv-key-{}", uuid::Uuid::new_v4()));
        let path = dir.join("nested/jwt.pem");

        let created = load_or_create(path.to_str().unwrap()).unwrap();
        lv_auth::jwt::JwtConfig::from_rsa_pem("test".into(), vec![], &created, 60, 60).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(load_or_create(path.to_str().unwrap()).unwrap(), created);

        fs::remove_dir_all(dir).unwrap();
    }
}
