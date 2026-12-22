use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::atomic::{run_blocking, write_atomic};
use crate::error::RegistryError;
use crate::types::{Endpoint, Serial, ZoneName};

pub const VERSION: u32 = 1;

/// On-disk format. Versioned; a different version refuses to start.
/// Contains ACME account passwords: the file is written with mode 0600.
#[derive(Debug, Serialize, Deserialize)]
pub struct StateFile {
    pub version: u32,
    pub endpoints: Vec<EndpointRecord>,
    pub zones: Vec<ZoneRecord>,
    pub accounts: Vec<AccountRecord>,
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            version: VERSION,
            endpoints: Vec::new(),
            zones: Vec::new(),
            accounts: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EndpointRecord {
    pub zone: ZoneName,
    pub endpoint: Endpoint,
    pub state: crate::endpoint::EndpointState,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ZoneRecord {
    pub zone: ZoneName,
    pub serial: Serial,
}

#[derive(Serialize, Deserialize)]
pub struct AccountRecord {
    pub host: crate::types::Fqdn,
    pub zone: ZoneName,
    pub username: String,
    pub password: String,
    pub subdomain: String,
    pub fulldomain: crate::types::Fqdn,
}

impl fmt::Debug for AccountRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountRecord")
            .field("host", &self.host)
            .field("zone", &self.zone)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("subdomain", &self.subdomain)
            .field("fulldomain", &self.fulldomain)
            .finish()
    }
}

pub async fn load(path: &Path) -> Result<StateFile, RegistryError> {
    let path = path.to_path_buf();
    run_blocking("read state", move || match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| RegistryError::State(format!("cannot parse state file: {e}"))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!("no state file, starting empty");
            Ok(StateFile::default())
        }
        Err(source) => Err(RegistryError::Io {
            what: "read state",
            source,
        }),
    })
    .await
}

pub async fn save(path: &Path, file: StateFile) -> Result<(), RegistryError> {
    let path = path.to_path_buf();
    run_blocking("write state", move || {
        let bytes = serde_json::to_vec_pretty(&file)
            .map_err(|e| RegistryError::State(format!("cannot encode state: {e}")))?;
        write_atomic(&path, &bytes, 0o600)
    })
    .await
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::AccountRecord;
    use crate::types::{Fqdn, ZoneName};

    #[test]
    fn debug_output_redacts_password() {
        let record = AccountRecord {
            host: Fqdn::parse("svc.a.com").expect("host"),
            zone: ZoneName::parse("a.com").expect("zone"),
            username: "user".to_owned(),
            password: "pw-secret-value".to_owned(),
            subdomain: "sub".to_owned(),
            fulldomain: Fqdn::parse("sub.auth.lab.lan").expect("fqdn"),
        };
        let text = format!("{record:?}");
        assert!(!text.contains("pw-secret-value"));
        assert!(text.contains("<redacted>"));
    }
}
