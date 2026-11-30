// Tests for `get_installation_id_for_repo` HTTP status mapping.
//
// Uses wiremock to provide a local mock GitHub API server so no real
// credentials are needed.  The key correctness property is that a 401
// response (transient JWT rejection) maps to `CoreError::Network` (retryable)
// — the inverse of `map_sdk_error`'s treatment of a general 401.

use super::*;
use github_bot_sdk::{
    auth::{
        AuthenticationProvider, GitHubAppId, Installation, InstallationId, InstallationPermissions,
        InstallationToken, JsonWebToken, Repository as SdkRepository,
    },
    error::AuthError,
};
use release_regent_core::CoreError;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

// ---------------------------------------------------------------------------
// Minimal mock auth provider that returns a working app JWT
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockAppAuth {
    token: String,
}

impl MockAppAuth {
    fn new() -> Self {
        Self {
            token: "fake-jwt-for-tests".to_string(),
        }
    }
}

#[async_trait::async_trait]
impl AuthenticationProvider for MockAppAuth {
    async fn app_token(&self) -> Result<JsonWebToken, AuthError> {
        let app_id = GitHubAppId::new(1);
        let expires_at = chrono::Utc::now() + chrono::Duration::minutes(10);
        Ok(JsonWebToken::new(self.token.clone(), app_id, expires_at))
    }

    async fn installation_token(
        &self,
        installation_id: InstallationId,
    ) -> Result<InstallationToken, AuthError> {
        let expires_at = chrono::Utc::now() + chrono::Duration::hours(1);
        Ok(InstallationToken::new(
            "fake-token".to_string(),
            installation_id,
            expires_at,
            InstallationPermissions::default(),
            Vec::new(),
        ))
    }

    async fn refresh_installation_token(
        &self,
        installation_id: InstallationId,
    ) -> Result<InstallationToken, AuthError> {
        self.installation_token(installation_id).await
    }

    async fn list_installations(&self) -> Result<Vec<Installation>, AuthError> {
        Ok(Vec::new())
    }

    async fn get_installation_repositories(
        &self,
        _installation_id: InstallationId,
    ) -> Result<Vec<SdkRepository>, AuthError> {
        Ok(Vec::new())
    }
}

// ---------------------------------------------------------------------------
// Helper: build a GitHubClient pointing at the mock server
// ---------------------------------------------------------------------------

fn make_app_client(mock_server: &MockServer) -> GitHubClient {
    GitHubClient::new_for_testing(MockAppAuth::new(), 0, &mock_server.uri())
        .expect("test client construction should not fail")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A 200 response with `{"id": 42}` should return `Ok(42)`.
#[tokio::test]
async fn test_get_installation_id_success_returns_id() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repos/owner/repo/installation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": 42 })))
        .mount(&server)
        .await;

    let client = make_app_client(&server);
    let result = client.get_installation_id_for_repo("owner", "repo").await;

    assert_eq!(result.unwrap(), 42);
}

/// A 401 response must map to `CoreError::Network` and be retryable.
///
/// This is the inverse of `map_sdk_error`'s treatment of a general 401
/// (which produces non-retryable `CoreError::Authentication`).  On the
/// installation endpoint a 401 means the JWT was transiently rejected; the
/// caller should retry with a fresh JWT.
#[tokio::test]
async fn test_get_installation_id_401_returns_retryable_network_error() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repos/owner/repo/installation"))
        .respond_with(ResponseTemplate::new(401).set_body_string("Unauthorized"))
        .mount(&server)
        .await;

    let client = make_app_client(&server);
    let err = client
        .get_installation_id_for_repo("owner", "repo")
        .await
        .unwrap_err();

    assert!(
        matches!(err, CoreError::Network { .. }),
        "401 should produce CoreError::Network, got: {:?}",
        err
    );
    assert!(
        err.is_retryable(),
        "401 installation error must be retryable so a fresh JWT is attempted"
    );
}

/// A 404 response means the app is not installed — non-retryable `CoreError::NotFound`.
#[tokio::test]
async fn test_get_installation_id_404_returns_not_found_non_retryable() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repos/owner/repo/installation"))
        .respond_with(ResponseTemplate::new(404).set_body_string("Not Found"))
        .mount(&server)
        .await;

    let client = make_app_client(&server);
    let err = client
        .get_installation_id_for_repo("owner", "repo")
        .await
        .unwrap_err();

    assert!(
        matches!(err, CoreError::NotFound { .. }),
        "404 should produce CoreError::NotFound, got: {:?}",
        err
    );
    assert!(
        !err.is_retryable(),
        "404 (app not installed) should not be retryable"
    );
}

/// A 500 response is a server-side transient error — retryable `CoreError::Network`.
#[tokio::test]
async fn test_get_installation_id_500_returns_retryable_network_error() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repos/owner/repo/installation"))
        .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
        .mount(&server)
        .await;

    let client = make_app_client(&server);
    let err = client
        .get_installation_id_for_repo("owner", "repo")
        .await
        .unwrap_err();

    assert!(
        matches!(err, CoreError::Network { .. }),
        "500 should produce CoreError::Network, got: {:?}",
        err
    );
    assert!(err.is_retryable(), "500 server error should be retryable");
}

/// A 403 response is a permanent client-side error — non-retryable `CoreError::GitHub`.
#[tokio::test]
async fn test_get_installation_id_403_returns_github_error_non_retryable() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repos/owner/repo/installation"))
        .respond_with(ResponseTemplate::new(403).set_body_string("Forbidden"))
        .mount(&server)
        .await;

    let client = make_app_client(&server);
    let err = client
        .get_installation_id_for_repo("owner", "repo")
        .await
        .unwrap_err();

    assert!(
        matches!(err, CoreError::GitHub { .. }),
        "403 should produce CoreError::GitHub, got: {:?}",
        err
    );
    assert!(
        !err.is_retryable(),
        "403 (forbidden) should not be retryable"
    );
}

// ---------------------------------------------------------------------------
// get_app_bot_login: GET /app -> "{slug}[bot]" (#223)
// ---------------------------------------------------------------------------

async fn bot_login_with_response(template: ResponseTemplate) -> CoreResult<String> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(template)
        .mount(&server)
        .await;
    let client = make_app_client(&server);
    client.get_app_bot_login().await
}

/// The bot login is the App slug with the `[bot]` suffix.
#[tokio::test]
async fn test_get_app_bot_login_returns_slug_with_bot_suffix() {
    let login = bot_login_with_response(
        ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({ "id": 1, "slug": "release-regent", "name": "RR" })),
    )
    .await;

    assert_eq!(login.unwrap(), "release-regent[bot]");
}

/// A different slug yields a different login: nothing is hard-coded.
#[tokio::test]
async fn test_get_app_bot_login_reflects_the_slug_from_the_response() {
    let login = bot_login_with_response(
        ResponseTemplate::new(200).set_body_json(serde_json::json!({ "slug": "my-regent" })),
    )
    .await;

    assert_eq!(login.unwrap(), "my-regent[bot]");
}

/// The slug is used verbatim (no case changes or trimming), and the display
/// `name` is never used.
#[tokio::test]
async fn test_get_app_bot_login_uses_slug_not_name_and_keeps_case() {
    let login = bot_login_with_response(
        ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({ "slug": "My-Regent", "name": "Totally Different" })),
    )
    .await;

    assert_eq!(login.unwrap(), "My-Regent[bot]");
}

/// The lookup is a single `GET /app`.
#[tokio::test]
async fn test_get_app_bot_login_issues_exactly_one_get_app_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "slug": "release-regent" })),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = make_app_client(&server);
    client.get_app_bot_login().await.unwrap();

    server.verify().await;
}

/// A response without a slug must fail closed, never produce `"[bot]"`.
#[tokio::test]
async fn test_get_app_bot_login_missing_slug_is_an_error() {
    let err = bot_login_with_response(
        ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": 1 })),
    )
    .await
    .unwrap_err();

    assert!(matches!(err, CoreError::GitHub { .. }), "{err:?}");
}

/// Null, empty, whitespace-only and non-string slugs fail closed.
#[tokio::test]
async fn test_get_app_bot_login_invalid_slug_is_an_error() {
    for slug in [
        serde_json::json!(null),
        serde_json::json!(""),
        serde_json::json!("   "),
        serde_json::json!(42),
        serde_json::json!(["release-regent"]),
    ] {
        let result = bot_login_with_response(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "slug": slug })),
        )
        .await;

        assert!(
            result.is_err(),
            "slug {slug} must be rejected, got {result:?}"
        );
    }
}

/// A body that is not JSON is an error.
#[tokio::test]
async fn test_get_app_bot_login_non_json_body_is_an_error() {
    let result =
        bot_login_with_response(ResponseTemplate::new(200).set_body_string("<html>nope</html>"))
            .await;

    assert!(result.is_err());
}

/// 401 is a transient JWT rejection: retryable network error.
#[tokio::test]
async fn test_get_app_bot_login_401_returns_retryable_network_error() {
    let err = bot_login_with_response(ResponseTemplate::new(401).set_body_string("Unauthorized"))
        .await
        .unwrap_err();

    assert!(matches!(err, CoreError::Network { .. }), "{err:?}");
    assert!(err.is_retryable());
}

/// 5xx is transient: retryable network error.
#[tokio::test]
async fn test_get_app_bot_login_503_returns_retryable_network_error() {
    let err = bot_login_with_response(ResponseTemplate::new(503).set_body_string("unavailable"))
        .await
        .unwrap_err();

    assert!(matches!(err, CoreError::Network { .. }), "{err:?}");
    assert!(err.is_retryable());
}

/// 403 is permanent: non-retryable GitHub error.
#[tokio::test]
async fn test_get_app_bot_login_403_returns_non_retryable_github_error() {
    let err = bot_login_with_response(ResponseTemplate::new(403).set_body_string("Forbidden"))
        .await
        .unwrap_err();

    assert!(matches!(err, CoreError::GitHub { .. }), "{err:?}");
    assert!(!err.is_retryable());
}

/// 404 must not produce a fabricated login.
#[tokio::test]
async fn test_get_app_bot_login_404_is_an_error() {
    let result = bot_login_with_response(ResponseTemplate::new(404).set_body_string("nf")).await;

    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// get_app_bot_login: caching, body truncation, slug trimming (#223 review)
// ---------------------------------------------------------------------------

/// A successful lookup is cached: later calls (also on scoped clones) do not
/// hit `GET /app` again.
#[tokio::test]
async fn test_get_app_bot_login_caches_success_across_calls_and_scoped_clients() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "slug": "release-regent" })),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = make_app_client(&server);
    assert_eq!(
        client.get_app_bot_login().await.unwrap(),
        "release-regent[bot]"
    );
    assert_eq!(
        client.get_app_bot_login().await.unwrap(),
        "release-regent[bot]"
    );
    let scoped = client.scoped_to(7);
    assert_eq!(
        scoped.get_app_bot_login().await.unwrap(),
        "release-regent[bot]"
    );

    server.verify().await;
}

/// A failed lookup is not cached: the next call retries and can succeed.
#[tokio::test]
async fn test_get_app_bot_login_failure_is_not_cached() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(ResponseTemplate::new(503).set_body_string("unavailable"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "slug": "release-regent" })),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = make_app_client(&server);
    assert!(client.get_app_bot_login().await.is_err());
    assert_eq!(
        client.get_app_bot_login().await.unwrap(),
        "release-regent[bot]"
    );

    server.verify().await;
}

/// Long upstream error bodies are truncated before being embedded in the error.
#[tokio::test]
async fn test_get_app_bot_login_error_body_is_truncated() {
    let long = "x".repeat(5_000);
    for status in [401_u16, 503, 403] {
        let err =
            bot_login_with_response(ResponseTemplate::new(status).set_body_string(long.clone()))
                .await
                .unwrap_err();
        let text = err.to_string();
        assert!(
            text.len() < 1_000,
            "status {status}: error text must be bounded, was {} bytes",
            text.len()
        );
        assert!(text.contains("truncated"), "status {status}: {text}");
    }
}

/// Multi-byte bodies are truncated on a character boundary (no panic).
#[tokio::test]
async fn test_get_app_bot_login_error_body_truncation_respects_char_boundaries() {
    let long = "é".repeat(5_000);
    let err = bot_login_with_response(ResponseTemplate::new(503).set_body_string(long))
        .await
        .unwrap_err();
    assert!(err.to_string().len() < 1_000);
}

/// The trimmed slug is used when building the login.
#[tokio::test]
async fn test_get_app_bot_login_uses_trimmed_slug() {
    let login = bot_login_with_response(
        ResponseTemplate::new(200).set_body_json(serde_json::json!({ "slug": "  my-regent \n" })),
    )
    .await;

    assert_eq!(login.unwrap(), "my-regent[bot]");
}
