mod auth;
mod error;
mod subscriptions;
mod xray_policy;

pub use auth::{AuthTokens, PasswordResetResult, RefreshedTokens, RegisterPending, User};
pub use error::ApiError;
pub use subscriptions::{Subscription, UsageResponse};
pub use xray_policy::XrayPolicyFetch;

use auth::{
    login, logout, refresh, register, request_password_reset, verify_password_reset,
    verify_register,
};
use subscriptions::{fetch_subscription_body, list_subscriptions, report_subscription_usage};
use xray_policy::fetch_xray_policy;

pub const DEFAULT_BASE_URL: &str = "https://aurestream-api.chilix.ccwu.cc/api";

/// HTTP client for the AureStream Worker API.
pub struct ApiClient {
    base: String,
    http: reqwest::Client,
}

impl ApiClient {
    pub fn new() -> Self {
        Self::with_base(DEFAULT_BASE_URL)
    }

    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            base: base.into(),
            // A bounded timeout is required: `auth_restore` calls `refresh`
            // before the user can enter the app, so an unresponsive server,
            // dead DNS, or captive portal must not hang startup forever.
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .connect_timeout(std::time::Duration::from_secs(10))
                .no_proxy()
                .build()
                .expect("reqwest client build"),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub async fn login(&self, email: &str, password: &str) -> Result<AuthTokens, ApiError> {
        login(&self.http, &self.base, email, password).await
    }

    /// Exchange a refresh token for a new token pair. The old refresh token is
    /// invalidated server-side, so the result must be persisted.
    pub async fn refresh(&self, refresh_token: &str) -> Result<RefreshedTokens, ApiError> {
        refresh(&self.http, &self.base, refresh_token).await
    }

    /// Revoke a refresh token server-side. Best-effort: the local session must
    /// be cleared regardless of the outcome.
    pub async fn logout(&self, refresh_token: &str) -> Result<(), ApiError> {
        logout(&self.http, &self.base, refresh_token).await
    }

    pub async fn register(&self, email: &str, password: &str) -> Result<RegisterPending, ApiError> {
        register(&self.http, &self.base, email, password).await
    }

    pub async fn verify_register(&self, email: &str, code: &str) -> Result<User, ApiError> {
        verify_register(&self.http, &self.base, email, code).await
    }

    pub async fn request_password_reset(&self, email: &str) -> Result<RegisterPending, ApiError> {
        request_password_reset(&self.http, &self.base, email).await
    }

    pub async fn verify_password_reset(
        &self,
        email: &str,
        code: &str,
        new_password: &str,
    ) -> Result<PasswordResetResult, ApiError> {
        verify_password_reset(&self.http, &self.base, email, code, new_password).await
    }

    pub async fn list_subscriptions(
        &self,
        access_token: &str,
    ) -> Result<Vec<Subscription>, ApiError> {
        list_subscriptions(&self.http, &self.base, access_token).await
    }

    /// Fetch the authenticated Xray policy from the Worker. Pass the cached ETag
    /// to receive `NotModified` when the version has not changed.
    pub async fn fetch_xray_policy(
        &self,
        access_token: &str,
        etag: Option<&str>,
    ) -> Result<XrayPolicyFetch, ApiError> {
        fetch_xray_policy(&self.http, &self.base, access_token, etag).await
    }

    /// Download raw subscription document from a provider URL (not the Worker API).
    pub async fn fetch_subscription_body(&self, url: &str) -> Result<String, ApiError> {
        fetch_subscription_body(&self.http, url).await
    }

    /// Add locally measured Xray traffic to a Worker subscription.
    pub async fn report_subscription_usage(
        &self,
        access_token: &str,
        subscription_id: &str,
        upload: u64,
        download: u64,
    ) -> Result<UsageResponse, ApiError> {
        report_subscription_usage(
            &self.http,
            &self.base,
            access_token,
            subscription_id,
            upload,
            download,
        )
        .await
    }
}

impl Default for ApiClient {
    fn default() -> Self {
        Self::new()
    }
}
