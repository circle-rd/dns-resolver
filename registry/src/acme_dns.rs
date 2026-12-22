use std::time::Duration;

use secrecy::SecretString;
use serde::Deserialize;

use crate::error::RegistryError;
use crate::types::Fqdn;

/// Credentials returned by acme-dns `POST /register`. The password is never logged or serialised
/// outside the state file.
pub struct RegisteredAccount {
    pub username: String,
    pub password: SecretString,
    pub subdomain: String,
    pub fulldomain: Fqdn,
}

#[derive(Deserialize)]
struct RegisterResponse {
    username: String,
    password: String,
    subdomain: String,
    fulldomain: String,
}

#[derive(serde::Serialize)]
pub struct UpdateBody<'a> {
    pub subdomain: &'a str,
    pub txt: &'a str,
}

pub const ACME_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct AcmeDnsClient {
    http: reqwest::Client,
    register_url: reqwest::Url,
    update_url: reqwest::Url,
}

impl AcmeDnsClient {
    pub fn new(upstream: &reqwest::Url) -> Result<Self, RegistryError> {
        let http = reqwest::Client::builder()
            .timeout(ACME_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| upstream_error(e.to_string()))?;
        let join = |path: &str| {
            upstream
                .join(path)
                .map_err(|e| upstream_error(format!("invalid upstream URL: {e}")))
        };
        Ok(Self {
            http,
            register_url: join("register")?,
            update_url: join("update")?,
        })
    }

    pub async fn register(&self) -> Result<RegisteredAccount, RegistryError> {
        let response = self
            .http
            .post(self.register_url.clone())
            .send()
            .await
            .map_err(|e| upstream_error(e.to_string()))?;
        if !response.status().is_success() {
            return Err(upstream_error(format!(
                "register HTTP {}",
                response.status()
            )));
        }
        let body: RegisterResponse = response
            .json()
            .await
            .map_err(|e| upstream_error(format!("invalid register response: {e}")))?;
        if body.username.is_empty() || body.password.is_empty() || body.subdomain.is_empty() {
            return Err(upstream_error("register response incomplete".to_owned()));
        }
        let fulldomain = Fqdn::parse(&body.fulldomain)
            .map_err(|e| upstream_error(format!("invalid register response: {e}")))?;
        Ok(RegisteredAccount {
            username: body.username,
            password: SecretString::from(body.password),
            subdomain: body.subdomain,
            fulldomain,
        })
    }

    pub async fn update(
        &self,
        username: &str,
        password: &str,
        body: &UpdateBody<'_>,
    ) -> Result<(reqwest::StatusCode, Vec<u8>), RegistryError> {
        let encoded = serde_json::to_vec(body)
            .map_err(|e| upstream_error(format!("cannot encode update: {e}")))?;
        let response = self
            .http
            .post(self.update_url.clone())
            .header("X-Api-User", username)
            .header("X-Api-Key", password)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(encoded)
            .send()
            .await
            .map_err(|e| upstream_error(e.to_string()))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| upstream_error(e.to_string()))?;
        Ok((status, bytes.to_vec()))
    }
}

fn upstream_error(detail: String) -> RegistryError {
    RegistryError::Upstream {
        service: "acme-dns",
        detail,
    }
}
