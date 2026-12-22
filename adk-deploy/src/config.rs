use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{DeployError, DeployResult};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeployClientConfig {
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

impl DeployClientConfig {
    pub fn default_path() -> DeployResult<PathBuf> {
        let base = dirs::config_dir().ok_or_else(|| DeployError::Config {
            message: "could not determine config directory".to_string(),
        })?;
        Ok(base.join("adk-deploy").join("config.json"))
    }

    pub fn load() -> DeployResult<Self> {
        let path = Self::default_path()?;
        if !path.exists() {
            return Ok(Self {
                endpoint: "http://127.0.0.1:8090".to_string(),
                token: None,
                workspace_id: None,
            });
        }
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw)
            .map_err(|error| DeployError::Config { message: error.to_string() })
    }

    /// Writes the configuration to [`default_path`](Self::default_path).
    ///
    /// The file holds the deploy token, so on Unix only its owner can read it (mode `0600`);
    /// a file an earlier version left readable to others is narrowed before it is written.
    pub fn save(&self) -> DeployResult<()> {
        self.save_to(&Self::default_path()?)
    }

    fn save_to(&self, path: &Path) -> DeployResult<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let payload = serde_json::to_string_pretty(self)
            .map_err(|error| DeployError::Config { message: error.to_string() })?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path)?;
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        file.write_all(payload.as_bytes())?;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn the_token_file_is_readable_by_its_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let config = DeployClientConfig { token: Some("t0ken".into()), ..Default::default() };
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let new = dir.path().join("adk-deploy/config.json");
        config.save_to(&new).unwrap();
        assert_eq!(mode(&new), 0o600);

        let old = dir.path().join("old.json");
        fs::write(&old, "{}").unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
        config.save_to(&old).unwrap();
        assert_eq!(mode(&old), 0o600);
        assert!(fs::read_to_string(&old).unwrap().contains("t0ken"));
    }
}
