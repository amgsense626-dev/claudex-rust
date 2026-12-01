#![allow(dead_code)]

//! GitHub OAuth 2.0 Device Flow (RFC 8628) implementation.
//!
//! This module implements the device authorization grant flow for GitHub,
//! allowing users to authenticate without a browser redirect. The flow:
//! 1. Request a device code from GitHub
//! 2. Display the user code and verification URL to the user
//! 3. Poll for access token while user completes authorization
//! 4. Store the token securely

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// GitHub's OAuth device authorization endpoint
const DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
/// GitHub's OAuth access token endpoint
const ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
/// Default client ID for Claudex (matches Doge Code's public client)
const DEFAULT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";

/// Response from GitHub's device code endpoint
#[derive(Debug, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Response from GitHub's access token endpoint
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum TokenResponse {
    Success(AccessToken),
    Error(TokenError),
}

#[derive(Debug, Deserialize)]
pub struct AccessToken {
    pub access_token: String,
    pub token_type: String,
    pub scope: String,
}

#[derive(Debug, Deserialize)]
pub struct TokenError {
    pub error: String,
    pub error_description: Option<String>,
}

/// Stored token with metadata
#[derive(Debug, Serialize, Deserialize)]
pub struct StoredToken {
    pub access_token: String,
    pub token_type: String,
    pub scope: String,
    #[serde(with = "time::serde::timestamp")]
    pub created_at: time::OffsetDateTime,
}

/// Device flow orchestrator
pub struct DeviceFlow {
    client_id: String,
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval: Duration,
    expires_at: std::time::Instant,
}

impl DeviceFlow {
    /// Initiate the device authorization flow with GitHub.
    /// Returns a DeviceFlow instance ready to poll for the token.
    pub async fn initiate() -> Result<Self> {
        Self::initiate_with_client_id(DEFAULT_CLIENT_ID).await
    }

    /// Initiate with a custom client ID (for testing or custom apps)
    pub async fn initiate_with_client_id(client_id: &str) -> Result<Self> {
        let client = reqwest::Client::new();

        let response = client
            .post(DEVICE_CODE_URL)
            .header("Accept", "application/json")
            .form(&[("client_id", client_id), ("scope", "repo,workflow")])
            .send()
            .await
            .context("Failed to request device code from GitHub")?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            anyhow::bail!(
                "GitHub device code request failed with status {}: {}",
                status,
                body
            );
        }

        let device_response: DeviceCodeResponse = response
            .json()
            .await
            .context("Failed to parse device code response")?;

        Ok(Self {
            client_id: client_id.to_owned(),
            device_code: device_response.device_code,
            user_code: device_response.user_code,
            verification_uri: device_response.verification_uri,
            interval: Duration::from_secs(device_response.interval),
            expires_at: std::time::Instant::now() + Duration::from_secs(device_response.expires_in),
        })
    }

    /// Display instructions to the user for completing authorization
    pub fn display_instructions(&self) {
        println!("\n╭─────────────────────────────────────────╮");
        println!("│  GitHub Device Authorization Required  │");
        println!("╰─────────────────────────────────────────╯\n");
        println!("To authorize Claudex, please:");
        println!("  1. Visit: {}", self.verification_uri);
        println!("  2. Enter code: {}\n", self.user_code);
        println!("Waiting for authorization...");
    }

    /// Poll for the access token until authorization completes or expires.
    /// This is a blocking call that handles the polling loop internally.
    pub async fn poll_token(&self) -> Result<AccessToken> {
        let client = reqwest::Client::new();

        loop {
            if std::time::Instant::now() > self.expires_at {
                anyhow::bail!("Device authorization expired. Please try again.");
            }

            tokio::time::sleep(self.interval).await;

            let response = client
                .post(ACCESS_TOKEN_URL)
                .header("Accept", "application/json")
                .form(&[
                    ("client_id", self.client_id.as_str()),
                    ("device_code", self.device_code.as_str()),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ])
                .send()
                .await
                .context("Failed to poll for access token")?;

            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                anyhow::bail!(
                    "GitHub token polling failed with status {}: {}",
                    status,
                    body
                );
            }

            let token_response: TokenResponse = response
                .json()
                .await
                .context("Failed to parse token response")?;

            match token_response {
                TokenResponse::Success(token) => {
                    println!("✓ Authorization successful!");
                    return Ok(token);
                }
                TokenResponse::Error(error) => match error.error.as_str() {
                    "authorization_pending" => {
                        // User hasn't authorized yet, keep polling
                        continue;
                    }
                    "slow_down" => {
                        // We're polling too fast, add extra delay
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        continue;
                    }
                    "expired_token" => {
                        anyhow::bail!("Device code expired. Please try again.");
                    }
                    "access_denied" => {
                        anyhow::bail!("Authorization was denied by the user.");
                    }
                    _ => {
                        anyhow::bail!(
                            "GitHub authorization error: {} - {}",
                            error.error,
                            error.error_description.unwrap_or_default()
                        );
                    }
                },
            }
        }
    }

    /// Run the complete device flow: initiate, display instructions, and poll for token
    pub async fn authorize() -> Result<AccessToken> {
        let flow = Self::initiate().await?;
        flow.display_instructions();
        flow.poll_token().await
    }
}

/// Get the path to the token storage file: ~/.claudex/github_token.json
pub fn token_path() -> Result<PathBuf> {
    let home = dirs::home_dir().context("Failed to determine home directory")?;
    Ok(home.join(".claudex").join("github_token.json"))
}

/// Store an access token to ~/.claudex/github_token.json
pub fn store_token(token: &AccessToken) -> Result<()> {
    let path = token_path()?;

    // Ensure parent directory exists
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("Failed to create .claudex directory")?;
    }

    let stored = StoredToken {
        access_token: token.access_token.clone(),
        token_type: token.token_type.clone(),
        scope: token.scope.clone(),
        created_at: time::OffsetDateTime::now_utc(),
    };

    let json = serde_json::to_string_pretty(&stored).context("Failed to serialize token")?;

    std::fs::write(&path, json).context("Failed to write token file")?;

    // Set restrictive permissions (Unix only)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path)?.permissions();
        perms.set_mode(0o600); // rw-------
        std::fs::set_permissions(&path, perms)?;
    }

    Ok(())
}

/// Load the stored token from ~/.claudex/github_token.json
pub fn load_token() -> Result<StoredToken> {
    let path = token_path()?;
    let json = std::fs::read_to_string(&path)
        .context("Failed to read token file (use /install-github-app --oauth to authenticate)")?;

    serde_json::from_str(&json).context("Failed to parse token file")
}

/// Check if a valid token exists
pub fn has_token() -> bool {
    token_path()
        .ok()
        .and_then(|path| std::fs::metadata(path).ok())
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_path_uses_home_claudex() {
        let path = token_path().expect("token path");
        assert!(path.to_string_lossy().contains(".claudex"));
        assert!(path.to_string_lossy().ends_with("github_token.json"));
    }

    #[test]
    fn stored_token_roundtrip() {
        let token = AccessToken {
            access_token: "gho_test123".to_owned(),
            token_type: "bearer".to_owned(),
            scope: "repo,workflow".to_owned(),
        };

        let stored = StoredToken {
            access_token: token.access_token.clone(),
            token_type: token.token_type.clone(),
            scope: token.scope.clone(),
            created_at: time::OffsetDateTime::now_utc(),
        };

        let json = serde_json::to_string(&stored).expect("serialize");
        let parsed: StoredToken = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(parsed.access_token, stored.access_token);
        assert_eq!(parsed.token_type, stored.token_type);
        assert_eq!(parsed.scope, stored.scope);
    }
}
