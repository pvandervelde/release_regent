//! GitHub client implementation using github-bot-sdk
//!
//! This crate provides implementations of [`GitOperations`] and [`GitHubOperations`] traits
//! using the github-bot-sdk library for GitHub API interactions.

use async_trait::async_trait;
use base64::Engine as _;
use github_bot_sdk::{
    auth::{
        cache::InMemoryTokenCache, tokens::GitHubAppAuth, AuthenticationProvider, InstallationId,
    },
    client::{
        ClientConfig, CreatePullRequestRequest, CreateReleaseRequest, GitHubClient as SdkClient,
        InstallationClient, UpdatePullRequestRequest, UpdateReleaseRequest,
    },
    error::ApiError,
};
use release_regent_core::{
    traits::{
        git_operations::{
            GetCommitsOptions, GitCommit, GitOperations, GitRepository, GitTag, GitTagType,
            GitUser as GitOpsUser, ListTagsOptions, TagSortOrder,
        },
        github_operations::{
            CollaboratorPermission, CreateIssueParams, CreatePullRequestParams,
            CreateReleaseParams, FileUpdate, GitHubOperations, GitUser as GitHubUser, Issue,
            IssueComment, IssueState, Label, ListIssuesOptions, PullRequest, PullRequestBranch,
            Release, Repository, Tag, UpdateReleaseParams,
        },
    },
    CoreError, CoreResult,
};
use std::sync::Arc;
use std::time::Duration as StdDuration;
use tracing::{debug, info, instrument, warn};

pub mod errors;
pub use errors::{Error, GitHubResult};

/// Maximum number of retry attempts for transient GitHub API failures.
///
/// Configured per `docs/specs/design/error-handling.md`: base delay 100 ms,
/// max delay 30 s, ±25 % jitter, **5 max attempts**.
pub(crate) const MAX_RETRIES: u32 = 5;

/// Retry delay (seconds) after a GitHub secondary (abuse-detection) rate limit.
///
/// GitHub recommends waiting at least 60 s before retrying after a secondary
/// rate limit response.
const SECONDARY_RATE_LIMIT_RETRY_SECS: u64 = 60;

pub mod auth;
pub use auth::{AuthConfig, EnvSecretProvider};

pub mod notification_sender;
pub use notification_sender::HttpNotificationSender;

// Re-export SDK types for convenience
pub use github_bot_sdk::auth::{GitHubAppId, InstallationId as SdkInstallationId, PrivateKey};

/// GitHub client that implements Release Regent's trait interfaces using github-bot-sdk
#[derive(Clone)]
pub struct GitHubClient {
    sdk_client: SdkClient,
    installation_id: InstallationId,
    /// The App's bot login (`{slug}[bot]`), cached after the first successful
    /// `GET /app`. Shared by every [`scoped_to`](GitHubClient::scoped_to) clone
    /// because it is a property of the App, not of an installation. Failures are
    /// never cached, so a transient error stays retryable.
    app_bot_login: Arc<tokio::sync::OnceCell<String>>,
}

impl GitHubClient {
    /// Create a new GitHub client with authentication provider.
    ///
    /// `installation_id` is the GitHub App installation identifier extracted
    /// from the incoming webhook payload (`installation.id`).  Pass `0` when
    /// constructing the client at startup before any webhook is received; call
    /// [`scoped_to`](GitHubClient::scoped_to) to obtain a per-request client
    /// with the correct installation ID before making any API calls.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::GitHub`] if the underlying SDK client cannot be built.
    #[allow(clippy::result_large_err)]
    pub fn new(
        auth_provider: impl AuthenticationProvider + 'static,
        installation_id: u64,
    ) -> CoreResult<Self> {
        let config = ClientConfig::default()
            .with_user_agent("release-regent/0.1.0")
            .with_timeout(StdDuration::from_secs(30))
            .with_max_retries(MAX_RETRIES);

        let sdk_client = SdkClient::builder(auth_provider)
            .config(config)
            .build()
            .map_err(|e| CoreError::GitHub {
                source: Box::new(e),
                context: None,
            })?;

        Ok(Self {
            sdk_client,
            installation_id: InstallationId::new(installation_id),
            app_bot_login: Arc::default(),
        })
    }

    /// Create a new GitHub client directly from [`AuthConfig`].
    ///
    /// The client is constructed without a bound installation ID (ID `0`).
    /// Call [`scoped_to`](GitHubClient::scoped_to) with the installation ID
    /// from each incoming webhook before making any API calls.
    ///
    /// This convenience constructor wires together all required SDK components:
    /// - [`auth::EnvSecretProvider`] for secret retrieval
    /// - [`auth::DefaultJwtSigner`] for RS256 JWT signing
    /// - [`auth::DefaultGitHubApiClient`] for installation token exchange
    /// - An in-memory token cache
    ///
    /// # Errors
    ///
    /// Returns an error if the private key in `auth_config` is malformed or
    /// if the underlying SDK client cannot be initialised.
    #[allow(clippy::result_large_err)]
    pub fn from_config(auth_config: AuthConfig) -> CoreResult<Self> {
        let secret_provider =
            auth::EnvSecretProvider::new(auth_config).map_err(|e| CoreError::GitHub {
                source: Box::new(e),
                context: None,
            })?;

        let jwt_signer = auth::DefaultJwtSigner::new();
        let api_client = auth::DefaultGitHubApiClient::new();
        let token_cache = InMemoryTokenCache::default();
        let auth_config_sdk = github_bot_sdk::auth::tokens::AuthConfig::default();

        let auth_provider = GitHubAppAuth::new(
            secret_provider,
            jwt_signer,
            api_client,
            token_cache,
            auth_config_sdk,
        );

        // Installation ID 0 is a placeholder; the real ID is supplied per-request
        // via `scoped_to()` after extracting it from the webhook payload.
        Self::new(auth_provider, 0)
    }

    /// Get the SDK client for direct access if needed
    #[must_use]
    pub fn sdk_client(&self) -> &SdkClient {
        &self.sdk_client
    }

    /// Create a new GitHub client pointing at a custom API base URL.
    ///
    /// For use in tests only — points the SDK client at a `wiremock::MockServer`
    /// and disables retries so tests fail fast.
    #[cfg(test)]
    pub(crate) fn new_for_testing(
        auth_provider: impl AuthenticationProvider + 'static,
        installation_id: u64,
        api_base_url: &str,
    ) -> CoreResult<Self> {
        let config = ClientConfig::default()
            .with_github_api_url(api_base_url)
            .with_max_retries(0);

        let sdk_client = SdkClient::builder(auth_provider)
            .config(config)
            .build()
            .map_err(|e| CoreError::GitHub {
                source: Box::new(e),
                context: None,
            })?;

        Ok(Self {
            sdk_client,
            installation_id: InstallationId::new(installation_id),
            app_bot_login: Arc::default(),
        })
    }

    /// Get an installation client for API operations
    async fn installation(&self) -> CoreResult<InstallationClient> {
        self.sdk_client
            .installation_by_id(self.installation_id)
            .await
            .map_err(|e| CoreError::GitHub {
                source: Box::new(e),
                context: None,
            })
    }
}

#[async_trait]
impl GitOperations for GitHubClient {
    #[instrument(skip(self))]
    async fn get_commits_between(
        &self,
        owner: &str,
        repo: &str,
        base: &str,
        head: &str,
        _options: GetCommitsOptions,
    ) -> CoreResult<Vec<GitCommit>> {
        info!(owner, repo, base, head, "Getting commits between");

        // Use the raw HTTP endpoint directly instead of the SDK helper.
        // The SDK's `compare_commits` deserialises the response into `FullCommit`
        // which has a required `comment_count: u32` field.  GitHub does not
        // include that field at the commit envelope level (it returns
        // `comments_url` there instead), so serde rejects the response with
        // "error decoding response body".
        let installation = self.installation().await?;
        let path = format!("/repos/{owner}/{repo}/compare/{base}...{head}");
        let response = installation.get(&path).await.map_err(map_sdk_error)?;
        let comparison: CompareApiResponse = response
            .json()
            .await
            .map_err(|e| CoreError::network(format!("GitHub HTTP client error: {e}")))?;

        // The GitHub compare endpoint returns at most 250 commits. When the
        // range spans more than 250 commits the response is silently truncated.
        // Emit a warning so operators can identify that version-bump and
        // changelog results may be incomplete.
        if comparison.ahead_by > comparison.commits.len() {
            warn!(
                owner,
                repo,
                base,
                head,
                ahead_by = comparison.ahead_by,
                returned = comparison.commits.len(),
                "GitHub compare API returned only {} of {} commits (250-commit limit). \
                 Version bump and changelog calculations may be incomplete. \
                 Consider paginating via /commits if full history is required.",
                comparison.commits.len(),
                comparison.ahead_by,
            );
        }

        Ok(comparison
            .commits
            .into_iter()
            .map(compare_envelope_to_git_commit)
            .collect())
    }

    #[instrument(skip(self))]
    async fn get_commit(&self, owner: &str, repo: &str, commit_sha: &str) -> CoreResult<GitCommit> {
        info!(owner, repo, commit_sha, "Getting commit");

        let installation = self.installation().await?;
        let sdk_commit = installation
            .repositories()
            .get_commit(owner, repo, commit_sha)
            .await
            .map_err(map_sdk_error)?;

        Ok(convert_sdk_commit_to_git_commit(sdk_commit))
    }

    #[instrument(skip(self))]
    async fn list_tags(
        &self,
        owner: &str,
        repo: &str,
        options: ListTagsOptions,
    ) -> CoreResult<Vec<GitTag>> {
        info!(owner, repo, "Listing tags");

        let installation = self.installation().await?;
        let sdk_tags = installation
            .repositories()
            .list_tags(owner, repo)
            .await
            .map_err(map_sdk_error)?;

        let mut tags: Vec<GitTag> = sdk_tags
            .into_iter()
            .map(convert_sdk_tag_to_git_tag)
            .collect();

        // Apply sorting if specified
        apply_tag_sorting(&mut tags, options.sort);

        // Apply pagination
        if let Some(offset) = options.offset {
            tags = tags.into_iter().skip(offset).collect();
        }
        if let Some(limit) = options.limit {
            tags.truncate(limit);
        }

        Ok(tags)
    }

    #[instrument(skip(self))]
    async fn get_tag(&self, owner: &str, repo: &str, tag_name: &str) -> CoreResult<GitTag> {
        info!(owner, repo, tag_name, "Getting tag");

        // SDK doesn't have get_tag, so we list all tags and find the one we need
        let installation = self.installation().await?;
        let sdk_tags = installation
            .repositories()
            .list_tags(owner, repo)
            .await
            .map_err(map_sdk_error)?;

        sdk_tags
            .into_iter()
            .find(|t| t.name == tag_name)
            .map(convert_sdk_tag_to_git_tag)
            .ok_or_else(|| CoreError::not_found(format!("tag '{tag_name}' not found")))
    }

    #[instrument(skip(self))]
    async fn tag_exists(&self, owner: &str, repo: &str, tag_name: &str) -> CoreResult<bool> {
        debug!(owner, repo, tag_name, "Checking if tag exists");

        match self.get_tag(owner, repo, tag_name).await {
            Ok(_) => Ok(true),
            Err(CoreError::NotFound { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    #[instrument(skip(self))]
    async fn get_head_commit(
        &self,
        owner: &str,
        repo: &str,
        branch: Option<&str>,
    ) -> CoreResult<GitCommit> {
        info!(owner, repo, branch = ?branch, "Getting HEAD commit");

        let installation = self.installation().await?;

        // Get repository to find default branch if not specified
        let branch_name = if let Some(b) = branch {
            b.to_string()
        } else {
            let repo_info = installation
                .repositories()
                .get(owner, repo)
                .await
                .map_err(map_sdk_error)?;
            repo_info.default_branch
        };

        // Get the branch to find its commit SHA
        let branch_info = installation
            .repositories()
            .get_branch(owner, repo, &branch_name)
            .await
            .map_err(map_sdk_error)?;

        let sdk_commit = installation
            .repositories()
            .get_commit(owner, repo, &branch_info.commit.sha)
            .await
            .map_err(map_sdk_error)?;

        Ok(convert_sdk_commit_to_git_commit(sdk_commit))
    }

    #[instrument(skip(self))]
    async fn get_repository_info(&self, owner: &str, repo: &str) -> CoreResult<GitRepository> {
        info!(owner, repo, "Getting repository info");

        let installation = self.installation().await?;
        let sdk_repo = installation
            .repositories()
            .get(owner, repo)
            .await
            .map_err(map_sdk_error)?;

        Ok(GitRepository {
            name: sdk_repo.name.clone(),
            owner: owner.to_string(),
            full_name: sdk_repo.full_name.clone(),
            default_branch: sdk_repo.default_branch.clone(),
            clone_url: sdk_repo.clone_url.clone(),
            ssh_url: sdk_repo.ssh_url.clone(),
            private: sdk_repo.private,
            description: sdk_repo.description.clone(),
        })
    }
}

#[async_trait]
impl GitHubOperations for GitHubClient {
    #[instrument(skip(self, params))]
    async fn create_pull_request(
        &self,
        owner: &str,
        repo: &str,
        params: CreatePullRequestParams,
    ) -> CoreResult<PullRequest> {
        info!(owner, repo, title = %params.title, "Creating pull request");

        let installation = self.installation().await?;

        let request = CreatePullRequestRequest {
            title: params.title,
            head: params.head,
            base: params.base,
            body: params.body,
            draft: Some(params.draft),
            milestone: None,
            maintainer_can_modify: Some(params.maintainer_can_modify),
        };

        let sdk_pr = installation
            .pull_requests()
            .create(owner, repo, request)
            .await
            .map_err(map_sdk_error)?;

        convert_sdk_pr_to_release_regent_pr(sdk_pr)
    }

    #[instrument(skip(self, params))]
    async fn create_release(
        &self,
        owner: &str,
        repo: &str,
        params: CreateReleaseParams,
    ) -> CoreResult<Release> {
        info!(owner, repo, tag_name = %params.tag_name, "Creating release");

        let installation = self.installation().await?;

        let request = CreateReleaseRequest {
            tag_name: params.tag_name,
            target_commitish: params.target_commitish,
            name: params.name,
            body: params.body,
            draft: Some(params.draft),
            prerelease: Some(params.prerelease),
            generate_release_notes: Some(params.generate_release_notes),
        };

        let sdk_release = installation
            .releases()
            .create(owner, repo, request)
            .await
            .map_err(map_sdk_error)?;

        Ok(convert_sdk_release_to_release_regent_release(sdk_release))
    }

    #[instrument(skip(self))]
    async fn create_tag(
        &self,
        owner: &str,
        repo: &str,
        tag_name: &str,
        commit_sha: &str,
        message: Option<String>,
        tagger: Option<GitHubUser>,
    ) -> CoreResult<Tag> {
        info!(owner, repo, tag_name, commit_sha, "Creating tag");

        let installation = self.installation().await?;

        // Use the SDK's create_tag method via repositories sub-client
        let _sdk_tag = installation
            .repositories()
            .create_tag(owner, repo, tag_name, commit_sha)
            .await
            .map_err(map_sdk_error)?;

        Ok(Tag {
            name: tag_name.to_string(),
            commit_sha: commit_sha.to_string(),
            message,
            tagger,
            created_at: None,
        })
    }

    #[instrument(skip(self))]
    async fn get_latest_release(&self, owner: &str, repo: &str) -> CoreResult<Option<Release>> {
        info!(owner, repo, "Getting latest release");

        let installation = self.installation().await?;

        match installation.releases().get_latest(owner, repo).await {
            Ok(sdk_release) => Ok(Some(convert_sdk_release_to_release_regent_release(
                sdk_release,
            ))),
            Err(e) if is_not_found_error(&e) => Ok(None),
            Err(e) => Err(map_sdk_error(e)),
        }
    }

    #[instrument(skip(self))]
    async fn get_pull_request(
        &self,
        owner: &str,
        repo: &str,
        pr_number: u64,
    ) -> CoreResult<PullRequest> {
        info!(owner, repo, pr_number, "Getting pull request");

        let installation = self.installation().await?;
        let sdk_pr = installation
            .pull_requests()
            .get(owner, repo, pr_number)
            .await
            .map_err(map_sdk_error)?;

        convert_sdk_pr_to_release_regent_pr(sdk_pr)
    }

    #[instrument(skip(self))]
    async fn get_release_by_tag(&self, owner: &str, repo: &str, tag: &str) -> CoreResult<Release> {
        info!(owner, repo, tag, "Getting release by tag");

        let installation = self.installation().await?;
        let sdk_release = installation
            .releases()
            .get_by_tag(owner, repo, tag)
            .await
            .map_err(map_sdk_error)?;

        Ok(convert_sdk_release_to_release_regent_release(sdk_release))
    }

    #[instrument(skip(self))]
    async fn list_releases(
        &self,
        owner: &str,
        repo: &str,
        _per_page: Option<u8>,
        _page: Option<u32>,
    ) -> CoreResult<Vec<Release>> {
        info!(owner, repo, "Listing releases");

        let installation = self.installation().await?;
        let sdk_releases = installation
            .releases()
            .list(owner, repo)
            .await
            .map_err(map_sdk_error)?;

        Ok(sdk_releases
            .into_iter()
            .map(convert_sdk_release_to_release_regent_release)
            .collect())
    }

    #[instrument(skip(self))]
    async fn update_pull_request(
        &self,
        owner: &str,
        repo: &str,
        pr_number: u64,
        title: Option<String>,
        body: Option<String>,
        state: Option<String>,
    ) -> CoreResult<PullRequest> {
        info!(owner, repo, pr_number, "Updating pull request");

        let installation = self.installation().await?;

        let request = UpdatePullRequestRequest {
            title,
            body,
            state,
            base: None,
        };

        let sdk_pr = installation
            .pull_requests()
            .update(owner, repo, pr_number, request)
            .await
            .map_err(map_sdk_error)?;

        convert_sdk_pr_to_release_regent_pr(sdk_pr)
    }

    /// Note: `per_page` and `page` parameters are ignored — this implementation
    /// always fetches all pages and returns a complete result set.
    #[instrument(skip(self))]
    async fn list_pull_requests(
        &self,
        owner: &str,
        repo: &str,
        state: Option<&str>,
        head: Option<&str>,
        base: Option<&str>,
        _per_page: Option<u8>,
        _page: Option<u32>,
    ) -> CoreResult<Vec<PullRequest>> {
        info!(
            owner,
            repo,
            state = state.unwrap_or("open"),
            "Listing pull requests"
        );

        // Use the raw HTTP endpoint instead of the SDK helper.
        // The SDK's `PullRequest.head.repo` / `.base.repo` fields are required
        // (non-Option), but GitHub returns `null` when a fork's repository has
        // been deleted, causing "error decoding response body" at runtime.
        let state_str = state.unwrap_or("open");
        let installation = self.installation().await?;
        let mut all_prs: Vec<PullRequest> = Vec::new();
        let mut page: Option<u32> = None;

        loop {
            let path = match page {
                Some(p) => {
                    format!("/repos/{owner}/{repo}/pulls?state={state_str}&per_page=100&page={p}")
                }
                None => format!("/repos/{owner}/{repo}/pulls?state={state_str}&per_page=100"),
            };

            let response = installation.get(&path).await.map_err(map_sdk_error)?;

            let next_page = response
                .headers()
                .get("Link")
                .and_then(|h| h.to_str().ok())
                .and_then(parse_next_page_from_link_header);

            let items: Vec<ListPrItem> = response
                .json()
                .await
                .map_err(|e| CoreError::network(format!("GitHub HTTP client error: {e}")))?;

            for pr_item in items {
                // Client-side head-branch prefix filter.
                if let Some(prefix) = head {
                    if !pr_item.head.branch_ref.starts_with(prefix) {
                        continue;
                    }
                }
                // Client-side base-branch exact-match filter.
                if let Some(base_branch) = base {
                    if pr_item.base.branch_ref != base_branch {
                        continue;
                    }
                }
                all_prs.push(list_pr_item_to_release_regent_pr(pr_item));
            }

            match next_page {
                Some(next) => page = Some(next),
                None => break,
            }
        }

        debug!(
            owner,
            repo,
            state = state_str,
            count = all_prs.len(),
            "list_pull_requests complete"
        );
        Ok(all_prs)
    }

    #[instrument(skip(self))]
    async fn search_pull_requests(
        &self,
        owner: &str,
        repo: &str,
        query: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        info!(owner, repo, query, "Searching pull requests");

        // Determine desired state from the query.  Default to "open" if
        // not specified, which matches the most common usage pattern.
        let state = if query.contains("is:closed") {
            "closed"
        } else if query.contains("is:all") {
            "all"
        } else {
            "open"
        };

        // Extract the head-branch prefix filter, e.g. `head:release/v*` → `"release/v"`.
        // The trailing `*` is a glob wildcard; we strip it and use starts_with matching.
        let head_prefix: Option<&str> = query
            .split_whitespace()
            .find_map(|token| token.strip_prefix("head:").map(|p| p.trim_end_matches('*')));

        // Use the raw HTTP endpoint instead of the SDK helper.
        // See the comment in list_pull_requests for why the SDK is bypassed.
        let installation = self.installation().await?;
        let mut all_prs: Vec<PullRequest> = Vec::new();
        let mut page: Option<u32> = None;

        loop {
            let path = match page {
                Some(p) => {
                    format!("/repos/{owner}/{repo}/pulls?state={state}&per_page=100&page={p}")
                }
                None => format!("/repos/{owner}/{repo}/pulls?state={state}&per_page=100"),
            };

            let response = installation.get(&path).await.map_err(map_sdk_error)?;

            let next_page = response
                .headers()
                .get("Link")
                .and_then(|h| h.to_str().ok())
                .and_then(parse_next_page_from_link_header);

            let items: Vec<ListPrItem> = response
                .json()
                .await
                .map_err(|e| CoreError::network(format!("GitHub HTTP client error: {e}")))?;

            for pr_item in items {
                // Filter by head branch prefix when specified.
                if let Some(prefix) = head_prefix {
                    if !pr_item.head.branch_ref.starts_with(prefix) {
                        continue;
                    }
                }
                all_prs.push(list_pr_item_to_release_regent_pr(pr_item));
            }

            match next_page {
                Some(next) => page = Some(next),
                None => break,
            }
        }

        debug!(
            owner,
            repo,
            query,
            count = all_prs.len(),
            "search_pull_requests complete"
        );
        Ok(all_prs)
    }

    #[instrument(skip(self, body))]
    async fn update_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        comment_id: u64,
        body: &str,
    ) -> CoreResult<()> {
        info!(owner, repo, comment_id, "Updating issue comment");

        let installation = self.installation().await?;
        let path = format!("/repos/{owner}/{repo}/issues/comments/{comment_id}");
        let request = serde_json::json!({ "body": body });
        let resp = installation
            .patch(&path, &request)
            .await
            .map_err(map_sdk_error)?;

        let status = resp.status().as_u16();
        if status != 200 {
            let resp_body = resp.text().await.unwrap_or_default();
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("PATCH /issues/comments failed with status {status}: {resp_body}"),
            )));
        }

        Ok(())
    }

    #[instrument(skip(self, params))]
    async fn update_release(
        &self,
        owner: &str,
        repo: &str,
        release_id: u64,
        params: UpdateReleaseParams,
    ) -> CoreResult<Release> {
        info!(owner, repo, release_id, "Updating release");

        let installation = self.installation().await?;

        let request = UpdateReleaseRequest {
            tag_name: None,
            target_commitish: None,
            name: params.name,
            body: params.body,
            draft: params.draft,
            prerelease: params.prerelease,
        };

        let sdk_release = installation
            .releases()
            .update(owner, repo, release_id, request)
            .await
            .map_err(map_sdk_error)?;

        Ok(convert_sdk_release_to_release_regent_release(sdk_release))
    }

    #[instrument(skip(self))]
    async fn create_branch(
        &self,
        owner: &str,
        repo: &str,
        branch_name: &str,
        sha: &str,
    ) -> CoreResult<()> {
        info!(owner, repo, branch_name, sha, "Creating branch");

        let installation = self.installation().await?;

        installation
            .repositories()
            .create_ref(owner, repo, &format!("refs/heads/{branch_name}"), sha)
            .await
            .map_err(|e| {
                // The SDK may surface the GitHub 422 "Reference already exists" response
                // as either ApiError::HttpError { status: 422 } or as ApiError::InvalidRequest
                // with the raw GitHub JSON body in the message field. Handle both.
                let is_already_exists = match &e {
                    github_bot_sdk::error::ApiError::HttpError { status: 422, .. } => true,
                    github_bot_sdk::error::ApiError::InvalidRequest { message } => {
                        message.contains("Reference already exists")
                    }
                    _ => false,
                };
                if is_already_exists {
                    CoreError::conflict(format!("branch '{branch_name}' already exists"))
                } else {
                    map_sdk_error(e)
                }
            })?;

        Ok(())
    }

    #[instrument(skip(self))]
    async fn delete_branch(&self, owner: &str, repo: &str, branch_name: &str) -> CoreResult<()> {
        info!(owner, repo, branch_name, "Deleting branch");

        let installation = self.installation().await?;

        installation
            .repositories()
            .delete_ref(owner, repo, &format!("heads/{branch_name}"))
            .await
            .map_err(map_sdk_error)?;

        Ok(())
    }

    #[instrument(skip(self))]
    async fn force_update_branch(
        &self,
        owner: &str,
        repo: &str,
        branch_name: &str,
        sha: &str,
    ) -> CoreResult<()> {
        info!(owner, repo, branch_name, sha, "Force-resetting branch tip");

        let installation = self.installation().await?;

        installation
            .repositories()
            .update_ref(owner, repo, &format!("heads/{branch_name}"), sha, true)
            .await
            .map_err(map_sdk_error)?;

        Ok(())
    }

    #[instrument(skip(self, body))]
    async fn create_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        body: &str,
    ) -> CoreResult<()> {
        info!(owner, repo, issue_number, "Creating issue comment");

        let installation = self.installation().await?;
        let request = github_bot_sdk::client::CreateCommentRequest {
            body: body.to_string(),
        };

        installation
            .issues()
            .create_comment(owner, repo, issue_number, request)
            .await
            .map_err(map_sdk_error)?;

        Ok(())
    }

    #[instrument(skip(self))]
    async fn get_collaborator_permission(
        &self,
        owner: &str,
        repo: &str,
        username: &str,
    ) -> CoreResult<CollaboratorPermission> {
        use release_regent_core::traits::github_operations::CollaboratorPermission;

        info!(owner, repo, username, "Checking collaborator permission");

        let installation = self.installation().await?;
        let path = format!("/repos/{owner}/{repo}/collaborators/{username}/permission");
        let response = installation.get(&path).await.map_err(map_sdk_error)?;
        let body: serde_json::Value = response.json().await.map_err(CoreError::github)?;

        let permission_str = body
            .get("permission")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("none");

        Ok(match permission_str {
            "admin" => CollaboratorPermission::Admin,
            "maintain" => CollaboratorPermission::Maintain,
            "write" => CollaboratorPermission::Write,
            "triage" => CollaboratorPermission::Triage,
            "read" => CollaboratorPermission::Read,
            "none" => CollaboratorPermission::None,
            other => {
                warn!(
                    owner,
                    repo,
                    username,
                    permission = other,
                    "Unrecognised GitHub collaborator permission string — \
                     treating as None; if this is a new GitHub permission level \
                     the CollaboratorPermission enum must be updated"
                );
                CollaboratorPermission::None
            }
        })
    }

    #[instrument(skip(self, labels))]
    async fn add_labels(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        labels: &[&str],
    ) -> CoreResult<()> {
        info!(owner, repo, issue_number, "Adding labels");

        let installation = self.installation().await?;
        let path = format!("/repos/{owner}/{repo}/issues/{issue_number}/labels");
        let body = serde_json::json!({ "labels": labels });
        installation
            .post(&path, &body)
            .await
            .map_err(map_sdk_error)?;
        Ok(())
    }

    #[instrument(skip(self))]
    async fn remove_label(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        label_name: &str,
    ) -> CoreResult<()> {
        info!(
            owner,
            repo,
            issue_number,
            label = label_name,
            "Removing label"
        );

        let installation = self.installation().await?;
        // GitHub returns 404 when the label is not on the issue; treat that as Ok.
        // ASSUMPTION: label names in this codebase match [a-zA-Z0-9:_.-]+ (e.g.
        // "rr:override-minor").  Only colons are percent-encoded here; spaces and
        // other characters are intentionally not handled because Release Regent's
        // own labels never contain them.
        let encoded = label_name.replace(':', "%3A");
        let path = format!("/repos/{owner}/{repo}/issues/{issue_number}/labels/{encoded}");
        match installation.delete(&path).await {
            Ok(_) | Err(github_bot_sdk::error::ApiError::HttpError { status: 404, .. }) => Ok(()),
            Err(e) => Err(map_sdk_error(e)),
        }
    }

    #[instrument(skip(self))]
    async fn list_pr_labels(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
    ) -> CoreResult<Vec<Label>> {
        info!(owner, repo, issue_number, "Listing PR labels");

        let installation = self.installation().await?;
        let path = format!("/repos/{owner}/{repo}/issues/{issue_number}/labels");
        let response = installation.get(&path).await.map_err(map_sdk_error)?;
        let raw: Vec<serde_json::Value> = response.json().await.map_err(CoreError::github)?;

        let labels = raw
            .into_iter()
            .map(|v| Label {
                id: v["id"].as_u64().unwrap_or(0),
                name: v["name"].as_str().unwrap_or("").to_string(),
                color: v["color"].as_str().unwrap_or("").to_string(),
                description: v["description"].as_str().map(str::to_string),
            })
            .collect();

        Ok(labels)
    }

    /// Note: this implementation always fetches all pages and returns a
    /// complete result set.
    #[instrument(skip(self))]
    async fn list_pull_requests_for_commit(
        &self,
        owner: &str,
        repo: &str,
        commit_sha: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        info!(owner, repo, commit_sha, "Listing pull requests for commit");

        // Use the raw HTTP endpoint instead of the SDK helper, matching
        // list_pull_requests's rationale: the SDK's `PullRequest.head.repo` /
        // `.base.repo` fields are required (non-Option), but GitHub returns
        // `null` when a fork's repository has been deleted.
        let installation = self.installation().await?;
        let mut all_prs: Vec<PullRequest> = Vec::new();
        let mut page: Option<u32> = None;

        loop {
            let path = match page {
                Some(p) => format!(
                    "/repos/{owner}/{repo}/commits/{commit_sha}/pulls?per_page=100&page={p}"
                ),
                None => format!("/repos/{owner}/{repo}/commits/{commit_sha}/pulls?per_page=100"),
            };

            let response = installation.get(&path).await.map_err(map_sdk_error)?;

            let next_page = response
                .headers()
                .get("Link")
                .and_then(|h| h.to_str().ok())
                .and_then(parse_next_page_from_link_header);

            let items: Vec<ListPrItem> = response
                .json()
                .await
                .map_err(|e| CoreError::network(format!("GitHub HTTP client error: {e}")))?;

            all_prs.extend(items.into_iter().map(list_pr_item_to_release_regent_pr));

            match next_page {
                Some(next) => page = Some(next),
                None => break,
            }
        }

        debug!(
            owner,
            repo,
            commit_sha,
            count = all_prs.len(),
            "list_pull_requests_for_commit complete"
        );
        Ok(all_prs)
    }

    #[instrument(skip(self))]
    async fn list_issue_comments(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
    ) -> CoreResult<Vec<IssueComment>> {
        info!(owner, repo, issue_number, "Listing issue comments");

        let installation = self.installation().await?;
        let path = format!("/repos/{owner}/{repo}/issues/{issue_number}/comments");
        let response = installation.get(&path).await.map_err(map_sdk_error)?;
        let raw: Vec<serde_json::Value> = response.json().await.map_err(CoreError::github)?;

        let comments = raw
            .into_iter()
            .map(|v| IssueComment {
                id: v["id"].as_u64().unwrap_or(0),
                body: v["body"].as_str().unwrap_or("").to_string(),
                user_login: v["user"]["login"].as_str().map(str::to_string),
            })
            .collect();

        Ok(comments)
    }

    #[instrument(skip(self, content, commit_message))]
    async fn upsert_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        commit_message: &str,
        content: &str,
        branch: &str,
    ) -> CoreResult<()> {
        info!(owner, repo, path, branch, "Upserting file on branch");

        let installation = self.installation().await?;

        // GET the existing file to retrieve its blob SHA (required for updates).
        // A 404 means the file doesn't exist yet, which is fine for creation.
        let get_path = format!(
            "/repos/{owner}/{repo}/contents/{}",
            urlencoding_encode(path)
        );
        let get_url_with_ref = format!("{get_path}?ref={}", urlencoding_encode_query_value(branch));

        let existing_sha: Option<String> = match installation.get(&get_url_with_ref).await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status == 200 {
                    let json: serde_json::Value = resp.json().await.map_err(CoreError::github)?;
                    json["sha"].as_str().map(str::to_owned)
                } else if status == 404 {
                    None
                } else {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(CoreError::github(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("GET /contents failed with status {status}: {body}"),
                    )));
                }
            }
            Err(ApiError::NotFound) => None,
            Err(e) => return Err(map_sdk_error(e)),
        };

        // Build the PUT request body.
        let encoded = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
        let mut body = serde_json::json!({
            "message": commit_message,
            "content": encoded,
            "branch": branch,
        });
        if let Some(sha) = existing_sha {
            body["sha"] = serde_json::Value::String(sha);
        }

        let response = installation
            .put(&get_path, &body)
            .await
            .map_err(map_sdk_error)?;

        let status = response.status().as_u16();
        if !(200..=201).contains(&status) {
            let resp_body = response.text().await.unwrap_or_default();
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("PUT /contents failed with status {status}: {resp_body}"),
            )));
        }

        info!(owner, repo, path, branch, "File upserted successfully");
        Ok(())
    }

    #[instrument(skip(self))]
    async fn get_file_content(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
    ) -> CoreResult<Option<String>> {
        info!(
            owner,
            repo, path, branch, "Getting file content from branch"
        );

        let installation = self.installation().await?;
        let get_url = format!(
            "/repos/{owner}/{repo}/contents/{}?ref={}",
            urlencoding_encode(path),
            urlencoding_encode_query_value(branch),
        );

        match installation.get(&get_url).await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status == 200 {
                    let json: serde_json::Value = resp.json().await.map_err(CoreError::github)?;
                    let encoded = json["content"]
                        .as_str()
                        .unwrap_or("")
                        .replace(['\n', '\r'], "");
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(&encoded)
                        .map_err(|e| {
                            CoreError::github(std::io::Error::new(
                                std::io::ErrorKind::Other,
                                format!("base64 decode for {path}: {e}"),
                            ))
                        })?;
                    let text = String::from_utf8(bytes).map_err(|e| {
                        CoreError::github(std::io::Error::new(
                            std::io::ErrorKind::Other,
                            format!("file {path} contains non-UTF-8 bytes: {e}"),
                        ))
                    })?;
                    Ok(Some(text))
                } else if status == 404 {
                    Ok(None)
                } else {
                    let body = resp.text().await.unwrap_or_default();
                    Err(CoreError::github(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("GET /contents failed with status {status}: {body}"),
                    )))
                }
            }
            Err(ApiError::NotFound) => Ok(None),
            Err(e) => Err(map_sdk_error(e)),
        }
    }

    #[instrument(skip(self, files))]
    async fn batch_commit_files(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        files: &[FileUpdate],
        message: &str,
    ) -> CoreResult<()> {
        if files.is_empty() {
            return Err(CoreError::invalid_input(
                "batch_commit_files",
                "files slice must not be empty".to_string(),
            ));
        }

        info!(
            owner,
            repo,
            branch,
            file_count = files.len(),
            "Committing files via Git Trees API"
        );

        let installation = self.installation().await?;

        // Step 1: Get the current HEAD commit SHA for the branch.
        let ref_url = format!("/repos/{owner}/{repo}/git/ref/heads/{branch}");
        let ref_resp = installation.get(&ref_url).await.map_err(map_sdk_error)?;
        let ref_status = ref_resp.status().as_u16();
        let ref_json: serde_json::Value = ref_resp.json().await.map_err(CoreError::github)?;
        if ref_status != 200 {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("GET ref failed with status {ref_status}"),
            )));
        }
        let head_sha = ref_json["object"]["sha"]
            .as_str()
            .ok_or_else(|| {
                CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "ref response missing object.sha",
                ))
            })?
            .to_owned();

        // Step 2: Get the base tree SHA from the HEAD commit.
        let commit_url = format!("/repos/{owner}/{repo}/git/commits/{head_sha}");
        let commit_resp = installation.get(&commit_url).await.map_err(map_sdk_error)?;
        let commit_json: serde_json::Value = commit_resp.json().await.map_err(CoreError::github)?;
        let base_tree_sha = commit_json["tree"]["sha"]
            .as_str()
            .ok_or_else(|| {
                CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "commit response missing tree.sha",
                ))
            })?
            .to_owned();

        // Step 3: Create a blob for each file.
        let mut tree_entries = Vec::with_capacity(files.len());
        for file in files {
            let encoded = base64::engine::general_purpose::STANDARD.encode(file.content.as_bytes());
            let blob_body = serde_json::json!({
                "content": encoded,
                "encoding": "base64",
            });
            let blob_url = format!("/repos/{owner}/{repo}/git/blobs");
            let blob_resp = installation
                .post(&blob_url, &blob_body)
                .await
                .map_err(map_sdk_error)?;
            let blob_status = blob_resp.status().as_u16();
            let blob_json: serde_json::Value = blob_resp.json().await.map_err(CoreError::github)?;
            if blob_status != 201 {
                return Err(CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!(
                        "POST /git/blobs failed with status {blob_status} for {}",
                        file.path
                    ),
                )));
            }
            let blob_sha = blob_json["sha"]
                .as_str()
                .ok_or_else(|| {
                    CoreError::github(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("blob response missing sha for {}", file.path),
                    ))
                })?
                .to_owned();
            tree_entries.push(serde_json::json!({
                "path": file.path,
                "mode": "100644",
                "type": "blob",
                "sha": blob_sha,
            }));
        }

        // Step 4: Create a new tree.
        let tree_body = serde_json::json!({
            "base_tree": base_tree_sha,
            "tree": tree_entries,
        });
        let tree_url = format!("/repos/{owner}/{repo}/git/trees");
        let tree_resp = installation
            .post(&tree_url, &tree_body)
            .await
            .map_err(map_sdk_error)?;
        let tree_status = tree_resp.status().as_u16();
        let tree_json: serde_json::Value = tree_resp.json().await.map_err(CoreError::github)?;
        if tree_status != 201 {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("POST /git/trees failed with status {tree_status}"),
            )));
        }
        let new_tree_sha = tree_json["sha"]
            .as_str()
            .ok_or_else(|| {
                CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "tree response missing sha",
                ))
            })?
            .to_owned();

        // Step 5: Create a new commit.
        let new_commit_body = serde_json::json!({
            "message": message,
            "tree": new_tree_sha,
            "parents": [head_sha],
        });
        let new_commit_url = format!("/repos/{owner}/{repo}/git/commits");
        let new_commit_resp = installation
            .post(&new_commit_url, &new_commit_body)
            .await
            .map_err(map_sdk_error)?;
        let new_commit_status = new_commit_resp.status().as_u16();
        let new_commit_json: serde_json::Value =
            new_commit_resp.json().await.map_err(CoreError::github)?;
        if new_commit_status != 201 {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("POST /git/commits failed with status {new_commit_status}"),
            )));
        }
        let new_commit_sha = new_commit_json["sha"]
            .as_str()
            .ok_or_else(|| {
                CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "new commit response missing sha",
                ))
            })?
            .to_owned();

        // Step 6: Update the branch ref to point to the new commit.
        let patch_ref_url = format!("/repos/{owner}/{repo}/git/refs/heads/{branch}");
        let patch_body = serde_json::json!({
            "sha": new_commit_sha,
            "force": false,
        });
        let patch_resp = installation
            .patch(&patch_ref_url, &patch_body)
            .await
            .map_err(map_sdk_error)?;
        let patch_status = patch_resp.status().as_u16();
        if patch_status != 200 {
            let body = patch_resp.text().await.unwrap_or_default();
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("PATCH /git/refs failed with status {patch_status}: {body}"),
            )));
        }

        info!(owner, repo, branch, commit_sha = %new_commit_sha, "Files committed successfully");
        Ok(())
    }

    #[instrument(skip(self, files))]
    async fn batch_commit_files_rebased(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        files: &[FileUpdate],
        message: &str,
        parent_sha: &str,
    ) -> CoreResult<()> {
        // Creates a commit whose parent is `parent_sha` (not the current
        // branch HEAD), then force-updates the branch to that new commit.
        // This avoids the race where setting branch = base_sha first makes
        // head == base of the open release PR, causing GitHub to auto-close it.

        if files.is_empty() {
            return Err(CoreError::invalid_input(
                "batch_commit_files_rebased",
                "files slice must not be empty".to_string(),
            ));
        }

        info!(
            owner,
            repo,
            branch,
            parent_sha,
            file_count = files.len(),
            "Committing files via Git Trees API (rebased onto explicit parent)"
        );

        let installation = self.installation().await?;

        // Step 1: Get the tree SHA from the explicit parent commit (not branch HEAD).
        let commit_url = format!("/repos/{owner}/{repo}/git/commits/{parent_sha}");
        let commit_resp = installation.get(&commit_url).await.map_err(map_sdk_error)?;
        let commit_status = commit_resp.status().as_u16();
        let commit_json: serde_json::Value = commit_resp.json().await.map_err(CoreError::github)?;
        if commit_status != 200 {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("GET /git/commits/{parent_sha} failed with status {commit_status}"),
            )));
        }
        let base_tree_sha = commit_json["tree"]["sha"]
            .as_str()
            .ok_or_else(|| {
                CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "parent commit response missing tree.sha",
                ))
            })?
            .to_owned();

        // Step 2: Create a blob for each file.
        let mut tree_entries = Vec::with_capacity(files.len());
        for file in files {
            let encoded = base64::engine::general_purpose::STANDARD.encode(file.content.as_bytes());
            let blob_body = serde_json::json!({
                "content": encoded,
                "encoding": "base64",
            });
            let blob_url = format!("/repos/{owner}/{repo}/git/blobs");
            let blob_resp = installation
                .post(&blob_url, &blob_body)
                .await
                .map_err(map_sdk_error)?;
            let blob_status = blob_resp.status().as_u16();
            let blob_json: serde_json::Value = blob_resp.json().await.map_err(CoreError::github)?;
            if blob_status != 201 {
                return Err(CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!(
                        "POST /git/blobs failed with status {blob_status} for {}",
                        file.path
                    ),
                )));
            }
            let blob_sha = blob_json["sha"]
                .as_str()
                .ok_or_else(|| {
                    CoreError::github(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("blob response missing sha for {}", file.path),
                    ))
                })?
                .to_owned();
            tree_entries.push(serde_json::json!({
                "path": file.path,
                "mode": "100644",
                "type": "blob",
                "sha": blob_sha,
            }));
        }

        // Step 3: Create a new tree based on the parent commit's tree.
        let tree_body = serde_json::json!({
            "base_tree": base_tree_sha,
            "tree": tree_entries,
        });
        let tree_url = format!("/repos/{owner}/{repo}/git/trees");
        let tree_resp = installation
            .post(&tree_url, &tree_body)
            .await
            .map_err(map_sdk_error)?;
        let tree_status = tree_resp.status().as_u16();
        let tree_json: serde_json::Value = tree_resp.json().await.map_err(CoreError::github)?;
        if tree_status != 201 {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("POST /git/trees failed with status {tree_status}"),
            )));
        }
        let new_tree_sha = tree_json["sha"]
            .as_str()
            .ok_or_else(|| {
                CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "tree response missing sha",
                ))
            })?
            .to_owned();

        // Step 4: Create a new commit with parent_sha as the explicit parent.
        let new_commit_body = serde_json::json!({
            "message": message,
            "tree": new_tree_sha,
            "parents": [parent_sha],
        });
        let new_commit_url = format!("/repos/{owner}/{repo}/git/commits");
        let new_commit_resp = installation
            .post(&new_commit_url, &new_commit_body)
            .await
            .map_err(map_sdk_error)?;
        let new_commit_status = new_commit_resp.status().as_u16();
        let new_commit_json: serde_json::Value =
            new_commit_resp.json().await.map_err(CoreError::github)?;
        if new_commit_status != 201 {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("POST /git/commits failed with status {new_commit_status}"),
            )));
        }
        let new_commit_sha = new_commit_json["sha"]
            .as_str()
            .ok_or_else(|| {
                CoreError::github(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "new commit response missing sha",
                ))
            })?
            .to_owned();

        // Step 5: Force-update the branch ref to the new commit.
        // force=true is required because the new commit's history (parent_sha)
        // does not include the current branch HEAD as an ancestor.
        let patch_ref_url = format!("/repos/{owner}/{repo}/git/refs/heads/{branch}");
        let patch_body = serde_json::json!({
            "sha": new_commit_sha,
            "force": true,
        });
        let patch_resp = installation
            .patch(&patch_ref_url, &patch_body)
            .await
            .map_err(map_sdk_error)?;
        let patch_status = patch_resp.status().as_u16();
        if patch_status != 200 {
            let body = patch_resp.text().await.unwrap_or_default();
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("PATCH /git/refs failed with status {patch_status}: {body}"),
            )));
        }

        info!(
            owner,
            repo,
            branch,
            commit_sha = %new_commit_sha,
            "Files committed successfully (rebased onto explicit parent)"
        );
        Ok(())
    }

    #[instrument(skip(self, params))]
    async fn create_issue(
        &self,
        owner: &str,
        repo: &str,
        params: CreateIssueParams,
    ) -> CoreResult<Issue> {
        if params.title.trim().is_empty() {
            return Err(CoreError::invalid_input("title", "title must not be empty"));
        }

        info!(owner, repo, title = %params.title, "Creating issue");

        let installation = self.installation().await?;
        let path = format!("/repos/{owner}/{repo}/issues");
        let body = serde_json::json!({
            "title": params.title,
            "body": params.body,
            "labels": params.labels,
            "assignees": params.assignees,
        });

        let response = installation
            .post(&path, &body)
            .await
            .map_err(map_sdk_error)?;
        let raw: serde_json::Value = response.json().await.map_err(CoreError::github)?;

        json_to_issue(&raw)
    }

    #[instrument(skip(self))]
    // The `json_to_issue` mapping closure returns `CoreResult<Issue>`, whose
    // large `Err` variant trips `clippy::result_large_err`; allow it here per
    // the crate-wide convention rather than boxing.
    #[allow(clippy::result_large_err)]
    async fn list_issues(
        &self,
        owner: &str,
        repo: &str,
        options: ListIssuesOptions,
    ) -> CoreResult<Vec<Issue>> {
        let state_str = match options.state {
            IssueState::Open => "open",
            IssueState::Closed => "closed",
            IssueState::All => "all",
        };

        info!(owner, repo, state = state_str, "Listing issues");

        let installation = self.installation().await?;

        // Build the shared label query fragment once.
        let labels_fragment = if options.labels.is_empty() {
            String::new()
        } else {
            let labels_param = urlencoding_encode_query_value(&options.labels.join(","));
            format!("&labels={labels_param}")
        };

        // Paginate with per_page=100 and accumulate across pages. The default
        // page size is 30, so a single request would silently truncate large
        // result sets — this breaks the notification idempotency check, which
        // scans open-issue bodies for a hidden marker and would otherwise miss
        // a marker beyond the first page and create a DUPLICATE issue.
        let mut all_issues: Vec<Issue> = Vec::new();
        let mut page: u32 = 1;

        loop {
            let path = format!(
                "/repos/{owner}/{repo}/issues?state={state_str}{labels_fragment}&per_page=100&page={page}"
            );

            let response = installation.get(&path).await.map_err(map_sdk_error)?;
            let raw: Vec<serde_json::Value> = response.json().await.map_err(CoreError::github)?;

            let page_len = raw.len();

            let page_issues = raw
                .into_iter()
                // GitHub's /issues endpoint also returns pull requests; PRs carry a
                // "pull_request" key that plain issues never have.
                .filter(|v| v.get("pull_request").is_none())
                .map(|v| json_to_issue(&v))
                .collect::<CoreResult<Vec<Issue>>>()?;

            all_issues.extend(page_issues);

            // A short page (fewer than the requested per_page) is the last page.
            if page_len < 100 {
                break;
            }
            page += 1;
        }

        Ok(all_issues)
    }

    #[instrument(skip(self))]
    async fn get_app_bot_login(&self) -> CoreResult<String> {
        self.app_bot_login
            .get_or_try_init(|| self.fetch_app_bot_login())
            .await
            .cloned()
    }

    #[instrument(skip(self))]
    async fn get_installation_id_for_repo(&self, owner: &str, repo: &str) -> CoreResult<u64> {
        info!(owner, repo, "Looking up installation ID for repository");
        let path = format!("/repos/{owner}/{repo}/installation");
        let response = self
            .sdk_client
            .get_as_app(&path)
            .await
            .map_err(map_sdk_error)?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let code = status.as_u16();
            return Err(match code {
                // A 401 from the installation endpoint means the JWT was
                // rejected by GitHub.  This is treated as a transient auth
                // token failure (clock skew, brief GitHub auth service hiccup)
                // per the error-handling spec; the event will be retried and a
                // fresh JWT will be used on the next attempt.
                401 => {
                    warn!(
                        owner,
                        repo,
                        status = code,
                        "Installation lookup returned 401 — transient JWT \
                         rejection; event will be retried"
                    );
                    CoreError::network(format!(
                        "installation lookup for {owner}/{repo} failed with 401 \
                         (transient auth token rejection): {body}"
                    ))
                }
                // 404 means the GitHub App is not installed on this repository.
                // This is a permanent configuration error, not a transient one.
                404 => {
                    warn!(
                        owner,
                        repo,
                        status = code,
                        "Installation lookup returned 404 — app may not be \
                         installed on this repository"
                    );
                    CoreError::not_found(format!(
                        "installation lookup for {owner}/{repo} failed with 404 \
                         (app not installed?): {body}"
                    ))
                }
                // 5xx responses are server-side errors — transient and retryable.
                s if s >= 500 => {
                    warn!(
                        owner,
                        repo,
                        status = code,
                        "Installation lookup returned server error — will retry"
                    );
                    CoreError::network(format!(
                        "installation lookup for {owner}/{repo} failed with \
                         server error {s}: {body}"
                    ))
                }
                // All other failures (403, other 4xx) are permanent.
                _ => CoreError::GitHub {
                    source: Box::new(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!(
                            "installation lookup for {owner}/{repo} failed with \
                             status {status}: {body}"
                        ),
                    )),
                    context: None,
                },
            });
        }

        let body: serde_json::Value = response.json().await.map_err(CoreError::github)?;
        body["id"].as_u64().ok_or_else(|| CoreError::GitHub {
            source: Box::new(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("installation lookup for {owner}/{repo}: response missing 'id' field"),
            )),
            context: None,
        })
    }

    fn scoped_to(&self, installation_id: u64) -> Self {
        Self {
            sdk_client: self.sdk_client.clone(),
            installation_id: InstallationId::new(installation_id),
            app_bot_login: Arc::clone(&self.app_bot_login),
        }
    }
}

/// Maximum number of characters of an upstream error body embedded in a
/// [`CoreError`] message.
const MAX_ERROR_BODY_CHARS: usize = 200;

/// Truncate an upstream error body to [`MAX_ERROR_BODY_CHARS`] characters (on a
/// character boundary), marking the cut.
fn truncate_error_body(body: &str) -> String {
    match body.char_indices().nth(MAX_ERROR_BODY_CHARS) {
        Some((idx, _)) => format!("{}... [truncated]", &body[..idx]),
        None => body.to_string(),
    }
}

impl GitHubClient {
    /// Look up the App's bot login with `GET /app` (App JWT).
    ///
    /// Callers should go through the cached
    /// [`get_app_bot_login`](GitHubOperations::get_app_bot_login).
    async fn fetch_app_bot_login(&self) -> CoreResult<String> {
        info!("Looking up the App's bot login");
        let response = self
            .sdk_client
            .get_as_app("/app")
            .await
            .map_err(map_sdk_error)?;

        let status = response.status();
        if !status.is_success() {
            let body = truncate_error_body(&response.text().await.unwrap_or_default());
            let code = status.as_u16();
            return Err(match code {
                // A 401 means GitHub rejected the JWT: transient (clock skew,
                // brief auth hiccup); the event is retried with a fresh JWT.
                401 => {
                    warn!(
                        status = code,
                        "App lookup returned 401 - transient JWT rejection; event will be retried"
                    );
                    CoreError::network(format!(
                        "app lookup failed with 401 (transient auth token rejection): {body}"
                    ))
                }
                // 5xx responses are server-side errors - transient and retryable.
                s if s >= 500 => {
                    warn!(
                        status = code,
                        "App lookup returned server error - will retry"
                    );
                    CoreError::network(format!("app lookup failed with server error {s}: {body}"))
                }
                // All other failures (403, other 4xx) are permanent.
                _ => CoreError::GitHub {
                    source: Box::new(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("app lookup failed with status {status}: {body}"),
                    )),
                    context: None,
                },
            });
        }

        let body: serde_json::Value = response.json().await.map_err(CoreError::github)?;
        match body["slug"].as_str().map(str::trim) {
            Some(slug) if !slug.is_empty() => Ok(format!("{slug}[bot]")),
            _ => Err(CoreError::GitHub {
                source: Box::new(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "app lookup: response missing a non-empty 'slug' field",
                )),
                context: None,
            }),
        }
    }
}

// ============================================================================
// Type conversion utilities
// ============================================================================

// Local types for GitHub compare API response deserialization.
//
// The SDK's `Comparison` / `FullCommit` structs require `comment_count` at the
// commit-envelope level, but GitHub's REST API does not include that field
// there (it places it inside the nested `commit` object and returns
// `comments_url` at the envelope level instead).  Deserialising the real
// GitHub response with the SDK types therefore fails at runtime.
//
// These private types map exactly to what GitHub actually returns.

#[derive(serde::Deserialize)]
struct CompareApiResponse {
    commits: Vec<CompareCommitEnvelope>,
    /// Number of commits that `head` is ahead of `base`.
    ///
    /// When this value is greater than `commits.len()` (which is capped at 250
    /// by the GitHub API), the commit list is truncated and callers will operate
    /// on an incomplete set.
    #[serde(default)]
    ahead_by: usize,
}

#[derive(serde::Deserialize)]
struct CompareCommitEnvelope {
    sha: String,
    commit: CompareCommitDetails,
    /// GitHub user record for the author (nullable — absent when the commit
    /// email doesn't match any GitHub account).
    author: Option<CompareGitHubUser>,
    /// GitHub user record for the committer (same nullability rules).
    committer: Option<CompareGitHubUser>,
    #[serde(default)]
    parents: Vec<CompareCommitParent>,
}

#[derive(serde::Deserialize)]
struct CompareCommitDetails {
    message: String,
    author: CompareGitSignature,
    committer: CompareGitSignature,
}

#[derive(serde::Deserialize)]
struct CompareGitSignature {
    name: String,
    email: String,
    date: chrono::DateTime<chrono::Utc>,
}

#[derive(serde::Deserialize)]
struct CompareGitHubUser {
    login: String,
}

#[derive(serde::Deserialize)]
struct CompareCommitParent {
    sha: String,
}

// ── List-PRs API local types ────────────────────────────────────────────────
//
// The SDK's `PullRequest` type has `head.repo: PullRequestRepo` (required).
// GitHub's REST API returns `null` for `head.repo` / `base.repo` when the
// head repository has been deleted (common with merged or closed forks).
// Using the SDK type therefore causes "error decoding response body" for any
// response that contains such a PR.
//
// These private types mirror what GitHub actually returns.

#[derive(serde::Deserialize)]
struct ListPrItem {
    number: u64,
    title: String,
    body: Option<String>,
    state: String,
    draft: bool,
    user: ListPrUser,
    head: ListPrBranch,
    base: ListPrBranch,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    merged_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(serde::Deserialize)]
struct ListPrBranch {
    #[serde(rename = "ref")]
    branch_ref: String,
    sha: String,
    /// `null` when the fork repository has been deleted.
    repo: Option<ListPrBranchRepo>,
}

#[derive(serde::Deserialize)]
struct ListPrBranchRepo {
    id: u64,
    name: String,
    full_name: String,
}

#[derive(serde::Deserialize)]
struct ListPrUser {
    login: String,
}

/// Convert a raw GitHub issue API JSON object into the core [`Issue`] type.
///
/// Shared by [`GitHubClient::create_issue`] (single-object response) and
/// [`GitHubClient::list_issues`] (array response, mapped element-wise).
// `CoreError` is a large enum; returning it in the `Err` variant trips
// `clippy::result_large_err`. This matches the crate-wide convention (see
// `HttpNotificationSender::new`) of allowing it rather than boxing every
// `CoreResult`.
#[allow(clippy::result_large_err)]
fn json_to_issue(v: &serde_json::Value) -> CoreResult<Issue> {
    // `number` is correctness-critical: the idempotency path feeds it to
    // `create_issue_comment`. A missing/non-integer `number` must be a hard
    // error rather than silently defaulting to `#0` (which would comment on the
    // wrong — or a non-existent — issue).
    let number = v["number"].as_u64().ok_or_else(|| {
        CoreError::invalid_input(
            "number",
            "GitHub issue response missing numeric `number` field",
        )
    })?;

    let labels = v["labels"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|l| Label {
            id: l["id"].as_u64().unwrap_or(0),
            name: l["name"].as_str().unwrap_or("").to_string(),
            color: l["color"].as_str().unwrap_or("").to_string(),
            description: l["description"].as_str().map(str::to_string),
        })
        .collect();

    Ok(Issue {
        number,
        title: v["title"].as_str().unwrap_or("").to_string(),
        body: v["body"].as_str().map(str::to_string),
        state: v["state"].as_str().unwrap_or("").to_string(),
        labels,
        html_url: v["html_url"].as_str().unwrap_or("").to_string(),
    })
}

/// Percent-encode a file path for use in a GitHub Contents API URL.
///
/// Only forward slashes are kept unencoded (they are valid path separators
/// in the GitHub API).  All other characters that are not unreserved in RFC
/// 3986 are percent-encoded.
fn urlencoding_encode(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            segment
                .bytes()
                .flat_map(|b| {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                        vec![b as char]
                    } else {
                        format!("%{b:02X}").chars().collect::<Vec<char>>()
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Percent-encode a query-string value for use in a GitHub API URL.
///
/// Encodes all bytes that are not RFC 3986 unreserved characters, including
/// `/` (unlike [`urlencoding_encode`] which preserves slashes as path
/// separators).  This is required for values placed in query parameters such
/// as `?ref=<branch>` where a branch name like `release/v1.2.3` would
/// otherwise be misinterpreted as a URL path component.
fn urlencoding_encode_query_value(value: &str) -> String {
    value
        .bytes()
        .flat_map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                vec![b as char]
            } else {
                format!("%{b:02X}").chars().collect::<Vec<char>>()
            }
        })
        .collect()
}

/// Parse the `Link` response header and return the page number from the
/// `rel="next"` URL, if present.
fn parse_next_page_from_link_header(header_value: &str) -> Option<u32> {
    for part in header_value.split(',') {
        let part = part.trim();
        if part.contains(r#"rel="next""#) {
            if let (Some(start), Some(end)) = (part.find('<'), part.find('>')) {
                let url = &part[start + 1..end];
                for param in url.split('?').nth(1).unwrap_or("").split('&') {
                    if let Some(val) = param.strip_prefix("page=") {
                        return val.parse().ok();
                    }
                }
            }
        }
    }
    None
}

/// Convert a raw GitHub list-PRs-API item into the core `PullRequest` type.
fn list_pr_item_to_release_regent_pr(pr: ListPrItem) -> PullRequest {
    let head_repo = pr.head.repo.as_ref();
    let base_repo = pr.base.repo.as_ref();

    let head_owner = head_repo
        .and_then(|r| r.full_name.split('/').next().map(str::to_string))
        .unwrap_or_default();
    let base_owner = base_repo
        .and_then(|r| r.full_name.split('/').next().map(str::to_string))
        .unwrap_or_default();

    PullRequest {
        number: pr.number,
        title: pr.title,
        body: pr.body,
        state: pr.state,
        draft: pr.draft,
        created_at: pr.created_at,
        updated_at: pr.updated_at,
        merged_at: pr.merged_at,
        user: GitHubUser {
            name: pr.user.login.clone(),
            email: format!("{}@users.noreply.github.com", pr.user.login),
            login: Some(pr.user.login),
        },
        head: PullRequestBranch {
            ref_name: pr.head.branch_ref,
            sha: pr.head.sha,
            repo: Repository {
                id: head_repo.map(|r| r.id).unwrap_or(0),
                name: head_repo.map(|r| r.name.clone()).unwrap_or_default(),
                full_name: head_repo.map(|r| r.full_name.clone()).unwrap_or_default(),
                owner: head_owner,
                description: None,
                private: false,
                default_branch: String::new(),
                clone_url: String::new(),
                ssh_url: String::new(),
                homepage: None,
            },
        },
        base: PullRequestBranch {
            ref_name: pr.base.branch_ref,
            sha: pr.base.sha,
            repo: Repository {
                id: base_repo.map(|r| r.id).unwrap_or(0),
                name: base_repo.map(|r| r.name.clone()).unwrap_or_default(),
                full_name: base_repo.map(|r| r.full_name.clone()).unwrap_or_default(),
                owner: base_owner,
                description: None,
                private: false,
                default_branch: String::new(),
                clone_url: String::new(),
                ssh_url: String::new(),
                homepage: None,
            },
        },
    }
}

/// Convert a raw GitHub compare-API commit envelope into the core `GitCommit` type.
fn compare_envelope_to_git_commit(commit: CompareCommitEnvelope) -> GitCommit {
    let message = commit.commit.message.clone();
    let subject = message.lines().next().unwrap_or("").to_string();
    let body_start: String = message.lines().skip(1).collect::<Vec<&str>>().join("\n");
    let body = {
        let trimmed = body_start.trim_start_matches('\n');
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };

    GitCommit {
        sha: commit.sha,
        author: GitOpsUser {
            name: commit.commit.author.name,
            email: commit.commit.author.email,
            login: commit.author.map(|u| u.login),
        },
        committer: GitOpsUser {
            name: commit.commit.committer.name,
            email: commit.commit.committer.email,
            login: commit.committer.map(|u| u.login),
        },
        author_date: commit.commit.author.date,
        commit_date: commit.commit.committer.date,
        message,
        subject,
        body,
        parents: commit.parents.into_iter().map(|p| p.sha).collect(),
        files: vec![],
    }
}

fn convert_sdk_commit_to_git_commit(commit: github_bot_sdk::client::FullCommit) -> GitCommit {
    let message = commit.commit.message.clone();
    let subject = message.lines().next().unwrap_or("").to_string();
    // Body is everything after the subject line and optional blank line
    let body_start: String = message.lines().skip(1).collect::<Vec<&str>>().join("\n");
    let body = {
        let trimmed = body_start.trim_start_matches('\n');
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };

    GitCommit {
        sha: commit.sha,
        author: GitOpsUser {
            name: commit.commit.author.name,
            email: commit.commit.author.email,
            login: commit.author.map(|u| u.login),
        },
        committer: GitOpsUser {
            name: commit.commit.committer.name,
            email: commit.commit.committer.email,
            login: commit.committer.map(|u| u.login),
        },
        author_date: commit.commit.author.date,
        commit_date: commit.commit.committer.date,
        message,
        subject,
        body,
        parents: commit.parents.into_iter().map(|p| p.sha).collect(),
        files: vec![], // FullCommit doesn't include file-level diff; use compare_commits if needed
    }
}

fn convert_sdk_tag_to_git_tag(tag: github_bot_sdk::client::Tag) -> GitTag {
    GitTag {
        name: tag.name,
        target_sha: tag.commit.sha,
        tag_type: GitTagType::Lightweight, // SDK doesn't distinguish
        message: None,
        tagger: None,
        created_at: None,
    }
}

fn convert_sdk_release_to_release_regent_release(
    release: github_bot_sdk::client::Release,
) -> Release {
    Release {
        id: release.id,
        tag_name: release.tag_name,
        target_commitish: release.target_commitish,
        name: release.name,
        body: release.body,
        draft: release.draft,
        prerelease: release.prerelease,
        created_at: release.created_at,
        published_at: release.published_at,
        author: GitHubUser {
            name: release.author.login.clone(),
            email: format!("{}@users.noreply.github.com", release.author.login),
            login: Some(release.author.login.clone()),
        },
    }
}

#[allow(clippy::unnecessary_wraps)]
#[allow(clippy::result_large_err)]
fn convert_sdk_pr_to_release_regent_pr(
    pr: github_bot_sdk::client::PullRequest,
) -> CoreResult<PullRequest> {
    // Extract owner from full_name since PullRequestRepo doesn't have owner field
    let head_owner = pr
        .head
        .repo
        .full_name
        .split('/')
        .next()
        .unwrap_or("unknown")
        .to_string();
    let base_owner = pr
        .base
        .repo
        .full_name
        .split('/')
        .next()
        .unwrap_or("unknown")
        .to_string();

    Ok(PullRequest {
        number: pr.number,
        title: pr.title,
        body: pr.body,
        state: pr.state,
        draft: pr.draft,
        created_at: pr.created_at,
        updated_at: pr.updated_at,
        merged_at: pr.merged_at,
        user: GitHubUser {
            name: pr.user.login.clone(),
            email: format!("{}@users.noreply.github.com", pr.user.login),
            login: Some(pr.user.login.clone()),
        },
        head: PullRequestBranch {
            ref_name: pr.head.branch_ref.clone(),
            sha: pr.head.sha.clone(),
            repo: Repository {
                id: pr.head.repo.id,
                name: pr.head.repo.name.clone(),
                full_name: pr.head.repo.full_name.clone(),
                owner: head_owner,
                description: None,
                private: false,
                default_branch: String::new(),
                clone_url: String::new(),
                ssh_url: String::new(),
                homepage: None,
            },
        },
        base: PullRequestBranch {
            ref_name: pr.base.branch_ref.clone(),
            sha: pr.base.sha.clone(),
            repo: Repository {
                id: pr.base.repo.id,
                name: pr.base.repo.name.clone(),
                full_name: pr.base.repo.full_name.clone(),
                owner: base_owner,
                description: None,
                private: false,
                default_branch: String::new(),
                clone_url: String::new(),
                ssh_url: String::new(),
                homepage: None,
            },
        },
    })
}

#[allow(clippy::needless_pass_by_value)]
fn apply_tag_sorting(tags: &mut [GitTag], sort: TagSortOrder) {
    match sort {
        TagSortOrder::NameAsc => tags.sort_by(|a, b| a.name.cmp(&b.name)),
        TagSortOrder::NameDesc => tags.sort_by(|a, b| b.name.cmp(&a.name)),
        TagSortOrder::CreationDateAsc => tags.sort_by(|a, b| a.created_at.cmp(&b.created_at)),
        TagSortOrder::CreationDateDesc => tags.sort_by(|a, b| b.created_at.cmp(&a.created_at)),
        TagSortOrder::SemanticVersionAsc | TagSortOrder::SemanticVersionDesc => {
            // Semantic version sorting would require parsing
            // For now, fall back to name sorting
            tags.sort_by(|a, b| a.name.cmp(&b.name));
            if matches!(sort, TagSortOrder::SemanticVersionDesc) {
                tags.reverse();
            }
        }
    }
}

/// Map an SDK `ApiError` to the most semantically accurate `CoreError` variant.
///
/// Correct mapping ensures that `CoreError::is_retryable()` returns `true` for
/// transient server faults (5xx, rate limits, timeouts, network) and `false` for
/// permanent client errors (4xx auth/validation failures).
#[allow(clippy::match_same_arms)] // explicit arms are intentional for clarity
fn map_sdk_error(error: ApiError) -> CoreError {
    match error {
        // ── Permanent: resource not found ───────────────────────────────────
        ApiError::NotFound => CoreError::not_found("GitHub resource not found"),

        // ── Permanent: authentication / authorisation failures ───────────────
        ApiError::AuthenticationFailed => {
            CoreError::authentication("GitHub API authentication failed (401)")
        }
        ApiError::AuthorizationFailed => {
            CoreError::authentication("GitHub API authorisation failed (403)")
        }

        // ── Transient: rate limiting ─────────────────────────────────────────
        ApiError::RateLimitExceeded { reset_at } => {
            // Compute seconds until the rate limit resets; floor at 1 s.
            let retry_after = {
                let secs = (reset_at - chrono::Utc::now()).num_seconds();
                u64::try_from(secs).unwrap_or(1).max(1)
            };
            CoreError::rate_limit_with_retry("GitHub primary rate limit exceeded", retry_after)
        }
        ApiError::SecondaryRateLimit => CoreError::rate_limit_with_retry(
            "GitHub secondary rate limit (abuse detection) exceeded",
            SECONDARY_RATE_LIMIT_RETRY_SECS,
        ),

        // ── Transient: request timed out ─────────────────────────────────────
        ApiError::Timeout => CoreError::timeout("GitHub API request", 30_000),

        // ── Mixed: HTTP status-code based classification ─────────────────────
        ApiError::HttpError { status, message } => match status {
            // Rate-limit via 429 (when the SDK returns HttpError instead of RateLimitExceeded)
            429 => CoreError::rate_limit_with_retry(format!("GitHub rate limit: {message}"), 60),
            // Auth failures
            401 => CoreError::authentication(format!("GitHub 401: {message}")),
            403 => CoreError::authentication(format!("GitHub 403: {message}")),
            // Not found
            404 => CoreError::not_found(format!("GitHub 404: {message}")),
            // Server errors → transient/retryable
            s if s >= 500 => CoreError::network(format!("GitHub server error {s}: {message}")),
            // Everything else (4xx validation errors) → permanent
            _ => CoreError::GitHub {
                source: Box::new(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("GitHub HTTP {status}: {message}"),
                )),
                context: None,
            },
        },

        // ── Transient: network / transport failures ──────────────────────────
        ApiError::HttpClientError(e) => {
            CoreError::network(format!("GitHub HTTP client error: {e}"))
        }

        // ── Permanent: client mistakes / config errors ───────────────────────
        ApiError::InvalidRequest { message } => CoreError::GitHub {
            source: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("GitHub invalid request: {message}"),
            )),
            context: None,
        },
        ApiError::Configuration { message } => {
            CoreError::config(format!("GitHub client configuration error: {message}"))
        }
        ApiError::TokenGenerationFailed { message } => {
            CoreError::authentication(format!("GitHub token generation failed: {message}"))
        }
        ApiError::TokenExchangeFailed { message } => {
            CoreError::authentication(format!("GitHub token exchange failed: {message}"))
        }

        // ── Permanent: JSON parsing error ────────────────────────────────────
        ApiError::JsonError(e) => CoreError::github(e),

        // ── Permanent: GraphQL errors ────────────────────────────────────────
        ApiError::GraphQlError { message } => CoreError::GitHub {
            source: Box::new(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("GitHub GraphQL error: {message}"),
            )),
            context: None,
        },
    }
}

fn is_not_found_error(error: &ApiError) -> bool {
    matches!(
        error,
        ApiError::NotFound | ApiError::HttpError { status: 404, .. }
    )
}

#[cfg(test)]
#[path = "installation_tests.rs"]
mod installation_tests;

#[cfg(test)]
#[path = "lib_tests.rs"]
mod lib_tests;

#[cfg(test)]
#[path = "models_tests.rs"]
mod models_tests;

#[cfg(test)]
#[path = "release_tests.rs"]
mod release_tests;

#[cfg(test)]
#[path = "pr_management_tests.rs"]
mod pr_management_tests;

#[cfg(test)]
#[path = "issue_management_tests.rs"]
mod issue_management_tests;
