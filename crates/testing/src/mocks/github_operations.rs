//! Mock implementation of `GitHubOperations` trait
//!
//! Provides a comprehensive mock implementation that supports all GitHub API
//! operations required by Release Regent without making actual API calls.

use crate::mocks::{CallResult, MockConfig, MockState, SharedMockState};
use async_trait::async_trait;
use release_regent_core::{
    traits::{
        git_operations::{
            GetCommitsOptions, GitCommit, GitRepository, GitTag, GitTagType, ListTagsOptions,
        },
        github_operations::{
            CollaboratorPermission, CreateIssueParams, CreatePullRequestParams,
            CreateReleaseParams, Issue, IssueComment, IssueState, Label, ListIssuesOptions,
            PullRequest, PullRequestBranch, Release, Repository, Tag, UpdateReleaseParams,
        },
    },
    CoreError, CoreResult, GitHubOperations, GitOperations,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

// ─── Type aliases to keep field types below the complexity threshold ──────────

type GetFileContentCalls = Arc<RwLock<Vec<(String, String, String, String)>>>;
type GetFileContentResponses =
    Arc<RwLock<HashMap<(String, String, String, String), Option<String>>>>;
type BatchCommitFilesCalls = Arc<RwLock<Vec<(String, String, String, Vec<String>, String)>>>;
type BatchCommitFilesRebasedCalls =
    Arc<RwLock<Vec<(String, String, String, Vec<String>, String, String)>>>;
type UpsertFileCalls = Arc<RwLock<Vec<(String, String, String, String, String, String)>>>;
type UpdateIssueCommentCalls = Arc<RwLock<Vec<(String, String, u64, String)>>>;

/// Mock implementation of `GitHubOperations` trait
///
/// This mock supports:
/// - Deterministic responses for reproducible testing
/// - Configurable error simulation
/// - Call tracking and verification
/// - Realistic data generation
/// - Performance testing support
///
/// # Example Usage
///
/// ```rust
/// use release_regent_testing::mocks::github_operations::MockGitHubOperations;
///
/// let mock = MockGitHubOperations::new()
///     .with_repository_exists(true)
///     .with_default_branch("main");
/// ```
#[derive(Debug)]
pub struct MockGitHubOperations {
    /// Shared state for tracking and configuration
    state: SharedMockState,
    /// Sequential counter for generating deterministic resource IDs (PR numbers, release IDs)
    next_id: Arc<AtomicU64>,
    /// Sequential counter for generating deterministic mock commit SHAs
    next_sha: Arc<AtomicU64>,
    /// Pre-configured repository data
    repositories: HashMap<String, Repository>,
    /// Pre-configured `GitCommit` data
    commits: HashMap<String, Vec<GitCommit>>,
    /// Pre-configured pull request data
    pull_requests: HashMap<String, Vec<PullRequest>>,
    /// Pre-configured tag data
    tags: HashMap<String, Vec<Tag>>,
    /// Pre-configured release data
    releases: HashMap<String, Vec<Release>>,
    /// Tracks created branch names (keyed `owner/repo` → `Vec<branch>`).
    ///
    /// `create_branch` inserts a name; `delete_branch` removes it.
    /// A name already present causes `create_branch` to return
    /// `CoreError::Conflict`, matching real GitHub 422 behaviour.
    branches: HashMap<String, Vec<String>>,
    /// Labels keyed `"owner/repo/issue_number"`.  Used by `list_pr_labels`,
    /// `add_labels` (appends), and `remove_label` (removes by name).
    /// The `search_pull_requests` label-filter also reads from this map.
    ///
    /// Wrapped in `Arc<RwLock<...>>` so that the `&self` async-trait methods
    /// can mutate the map without requiring `&mut self`.
    pr_labels: Arc<RwLock<HashMap<String, Vec<Label>>>>,
    /// Configurable collaborator permission returned by
    /// `get_collaborator_permission` for any username.
    /// `None` defaults to `CollaboratorPermission::Write`.
    collaborator_permission: Option<CollaboratorPermission>,
    /// Bot login returned by `get_app_bot_login`; `None` means `release-regent[bot]`.
    app_bot_login: Option<String>,
    /// Per-method error overrides.  Key is the method name string; value is the
    /// error message to return.  Takes precedence over global failure simulation.
    method_errors: HashMap<String, String>,
    /// Recorded `upsert_file` calls: (owner, repo, path, commit_message, content, branch).
    ///
    /// Wrapped in `Arc<RwLock<...>>` so that the `&self` async-trait methods
    /// can mutate the vec without requiring `&mut self`.
    upsert_file_calls: UpsertFileCalls,
    /// Recorded `get_file_content` calls: (owner, repo, path, branch).
    get_file_content_calls: GetFileContentCalls,
    /// Configurable responses for `get_file_content`. Key is (owner, repo, path, branch).
    get_file_content_responses: GetFileContentResponses,
    /// Recorded `batch_commit_files` calls: (owner, repo, branch, file_paths, message).
    batch_commit_files_calls: BatchCommitFilesCalls,
    /// Recorded `batch_commit_files_rebased` calls: (owner, repo, branch, file_paths, message, parent_sha).
    batch_commit_files_rebased_calls: BatchCommitFilesRebasedCalls,
    /// Issue comments keyed `"owner/repo/issue_number"`. Used by
    /// `list_issue_comments` (returns the vec) and `update_issue_comment`
    /// (replaces the body of the matching comment by id).
    issue_comments: Arc<RwLock<HashMap<String, Vec<IssueComment>>>>,
    /// Recorded `list_issue_comments` calls: (owner, repo, issue_number).
    list_issue_comments_calls: Arc<RwLock<Vec<(String, String, u64)>>>,
    /// Recorded `update_issue_comment` calls: (owner, repo, comment_id, body).
    update_issue_comment_calls: UpdateIssueCommentCalls,
    /// Issues keyed `"owner/repo"`. Used by `list_issues` (returns the vec,
    /// filtered by state/labels) and `create_issue` (appends a new issue).
    issues: Arc<RwLock<HashMap<String, Vec<Issue>>>>,
    /// Recorded `create_issue` calls: (owner, repo, params).
    create_issue_calls: Arc<RwLock<Vec<(String, String, CreateIssueParams)>>>,
    /// Recorded `list_issues` calls: (owner, repo, options).
    list_issues_calls: Arc<RwLock<Vec<(String, String, ListIssuesOptions)>>>,
}

impl MockGitHubOperations {
    /// Get the total number of calls made
    ///
    /// # Returns
    /// Total call count
    pub async fn call_count(&self) -> u64 {
        self.state.read().await.call_count()
    }

    /// Get the call history for verification
    ///
    /// # Returns
    /// Reference to all recorded method calls
    pub async fn call_history(&self) -> Vec<crate::mocks::CallInfo> {
        self.state.read().await.call_history().to_vec()
    }

    /// Check if quota has been exceeded
    async fn check_quota(&self) -> CoreResult<()> {
        if self.state.read().await.is_quota_exceeded() {
            return Err(CoreError::rate_limit("Mock quota exceeded"));
        }
        Ok(())
    }

    /// Create a new mock with default configuration
    ///
    /// Returns a mock configured for basic testing scenarios with:
    /// - Deterministic behavior enabled
    /// - Call tracking enabled
    /// - No failure simulation
    /// - Zero latency simulation
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(MockState::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            next_sha: Arc::new(AtomicU64::new(1)),
            repositories: HashMap::new(),
            commits: HashMap::new(),
            pull_requests: HashMap::new(),
            tags: HashMap::new(),
            releases: HashMap::new(),
            branches: HashMap::new(),
            pr_labels: Arc::new(RwLock::new(HashMap::new())),
            collaborator_permission: None,
            app_bot_login: None,
            method_errors: HashMap::new(),
            upsert_file_calls: Arc::new(RwLock::new(Vec::new())),
            get_file_content_calls: Arc::new(RwLock::new(Vec::new())),
            get_file_content_responses: Arc::new(RwLock::new(HashMap::new())),
            batch_commit_files_calls: Arc::new(RwLock::new(Vec::new())),
            batch_commit_files_rebased_calls: Arc::new(RwLock::new(Vec::new())),
            issue_comments: Arc::new(RwLock::new(HashMap::new())),
            list_issue_comments_calls: Arc::new(RwLock::new(Vec::new())),
            update_issue_comment_calls: Arc::new(RwLock::new(Vec::new())),
            issues: Arc::new(RwLock::new(HashMap::new())),
            create_issue_calls: Arc::new(RwLock::new(Vec::new())),
            list_issues_calls: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Return all recorded `upsert_file` calls.
    ///
    /// Each element is `(owner, repo, path, commit_message, content, branch)`.
    pub async fn upsert_file_calls(&self) -> Vec<(String, String, String, String, String, String)> {
        self.upsert_file_calls.read().await.clone()
    }

    /// Return all recorded `get_file_content` calls.
    ///
    /// Each element is `(owner, repo, path, branch)`.
    pub async fn get_file_content_calls(&self) -> Vec<(String, String, String, String)> {
        self.get_file_content_calls.read().await.clone()
    }

    /// Configure a response for a specific `get_file_content` call.
    pub async fn with_file_content(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
        content: Option<String>,
    ) {
        self.get_file_content_responses.write().await.insert(
            (
                owner.to_string(),
                repo.to_string(),
                path.to_string(),
                branch.to_string(),
            ),
            content,
        );
    }

    /// Return all recorded `batch_commit_files` calls.
    ///
    /// Each element is `(owner, repo, branch, file_paths, message)`.
    pub async fn batch_commit_files_calls(
        &self,
    ) -> Vec<(String, String, String, Vec<String>, String)> {
        self.batch_commit_files_calls.read().await.clone()
    }

    /// Return all recorded `batch_commit_files_rebased` calls.
    ///
    /// Each element is `(owner, repo, branch, file_paths, message, parent_sha)`.
    pub async fn batch_commit_files_rebased_calls(
        &self,
    ) -> Vec<(String, String, String, Vec<String>, String, String)> {
        self.batch_commit_files_rebased_calls.read().await.clone()
    }

    /// Seed an existing issue for a repository, returned by `list_issues` and
    /// findable by `create_issue`'s idempotency callers.
    pub async fn with_issue(&self, owner: &str, repo: &str, issue: Issue) {
        let key = format!("{owner}/{repo}");
        self.issues
            .write()
            .await
            .entry(key)
            .or_default()
            .push(issue);
    }

    /// Return all recorded `create_issue` calls: `(owner, repo, params)`.
    pub async fn create_issue_calls(&self) -> Vec<(String, String, CreateIssueParams)> {
        self.create_issue_calls.read().await.clone()
    }

    /// Return all recorded `list_issues` calls: `(owner, repo, options)`.
    pub async fn list_issues_calls(&self) -> Vec<(String, String, ListIssuesOptions)> {
        self.list_issues_calls.read().await.clone()
    }

    /// Record a method call for tracking
    async fn record_call(&self, method: &str, parameters: &str, result: CallResult) {
        self.state
            .write()
            .await
            .record_call(method, parameters, result);
    }

    /// Check if should simulate failure
    async fn should_simulate_failure(&self) -> bool {
        self.state.read().await.should_simulate_failure()
    }

    /// Simulate latency if configured
    async fn simulate_latency(&self) {
        self.state.read().await.simulate_latency().await;
    }

    /// Configure the mock with `GitCommit` data for a repository
    ///
    /// # Parameters
    /// - `owner`: Repository owner
    /// - `name`: Repository name
    /// - `commits`: List of commits to return
    ///
    /// # Returns
    /// Self for method chaining
    #[must_use]
    pub fn with_commits(mut self, owner: &str, name: &str, commits: Vec<GitCommit>) -> Self {
        let key = format!("{owner}/{name}");
        self.commits.insert(key, commits);
        self
    }

    /// Create a new mock with custom configuration
    ///
    /// # Parameters
    /// - `config`: Mock behavior configuration
    ///
    /// # Returns
    /// Configured mock instance
    #[must_use]
    pub fn with_config(config: MockConfig) -> Self {
        Self {
            state: Arc::new(RwLock::new(MockState::with_config(config))),
            next_id: Arc::new(AtomicU64::new(1)),
            next_sha: Arc::new(AtomicU64::new(1)),
            repositories: HashMap::new(),
            commits: HashMap::new(),
            pull_requests: HashMap::new(),
            tags: HashMap::new(),
            releases: HashMap::new(),
            branches: HashMap::new(),
            pr_labels: Arc::new(RwLock::new(HashMap::new())),
            collaborator_permission: None,
            app_bot_login: None,
            method_errors: HashMap::new(),
            upsert_file_calls: Arc::new(RwLock::new(Vec::new())),
            get_file_content_calls: Arc::new(RwLock::new(Vec::new())),
            get_file_content_responses: Arc::new(RwLock::new(HashMap::new())),
            batch_commit_files_calls: Arc::new(RwLock::new(Vec::new())),
            batch_commit_files_rebased_calls: Arc::new(RwLock::new(Vec::new())),
            issue_comments: Arc::new(RwLock::new(HashMap::new())),
            list_issue_comments_calls: Arc::new(RwLock::new(Vec::new())),
            update_issue_comment_calls: Arc::new(RwLock::new(Vec::new())),
            issues: Arc::new(RwLock::new(HashMap::new())),
            create_issue_calls: Arc::new(RwLock::new(Vec::new())),
            list_issues_calls: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Configure the mock with a default branch name
    ///
    /// # Parameters
    /// - `branch`: Default branch name
    ///
    /// # Returns
    /// Self for method chaining
    #[must_use]
    pub fn with_default_branch(mut self, branch: &str) -> Self {
        // Update existing repositories with the new default branch
        for repository in self.repositories.values_mut() {
            repository.default_branch = branch.to_string();
        }
        self
    }

    /// Configure the mock with release data for a repository
    ///
    /// # Parameters
    /// - `owner`: Repository owner
    /// - `name`: Repository name
    /// - `releases`: List of releases to return
    ///
    /// # Returns
    /// Self for method chaining
    #[must_use]
    pub fn with_releases(mut self, owner: &str, name: &str, releases: Vec<Release>) -> Self {
        let key = format!("{owner}/{name}");
        self.releases.insert(key, releases);
        self
    }

    /// Configure the mock to return a specific repository
    ///
    /// # Parameters
    /// - `owner`: Repository owner
    /// - `name`: Repository name
    /// - `repository`: Repository data to return
    ///
    /// # Returns
    /// Self for method chaining
    #[must_use]
    pub fn with_repository(mut self, owner: &str, name: &str, repository: Repository) -> Self {
        let key = format!("{owner}/{name}");
        self.repositories.insert(key, repository);
        self
    }

    /// Configure the mock to indicate if a repository exists
    ///
    /// # Parameters
    /// - `exists`: Whether the repository should exist
    ///
    /// # Returns
    /// Self for method chaining
    #[must_use]
    pub fn with_repository_exists(self, exists: bool) -> Self {
        if exists {
            self.with_repository(
                "test",
                "repo",
                Repository {
                    id: 12345,
                    name: "repo".to_string(),
                    full_name: "test/repo".to_string(),
                    private: false,
                    owner: "test".to_string(),
                    description: Some("Test repository".to_string()),
                    ssh_url: "git@github.com:test/repo.git".to_string(),
                    clone_url: "https://github.com/test/repo.git".to_string(),
                    homepage: None,
                    default_branch: "main".to_string(),
                },
            )
        } else {
            self
        }
    }

    /// Configure the mock with pull request data for a repository
    ///
    /// # Parameters
    /// - `owner`: Repository owner
    /// - `repo`: Repository name
    /// - `prs`: List of pull requests to return
    ///
    /// # Returns
    /// Self for method chaining
    #[must_use]
    pub fn with_pull_requests(mut self, owner: &str, repo: &str, prs: Vec<PullRequest>) -> Self {
        let key = format!("{owner}/{repo}");
        self.pull_requests.insert(key, prs);
        self
    }

    /// Configure the mock with tag data for a repository
    ///
    /// # Parameters
    /// - `owner`: Repository owner
    /// - `name`: Repository name
    /// - `tags`: List of tags to return
    ///
    /// # Returns
    /// Self for method chaining
    #[must_use]
    pub fn with_tags(mut self, owner: &str, name: &str, tags: Vec<Tag>) -> Self {
        let key = format!("{owner}/{name}");
        self.tags.insert(key, tags);
        self
    }

    /// Pre-populate the mock branch registry for a repository.
    ///
    /// Any branch name in `branches` will cause subsequent `create_branch`
    /// calls for that name to return `CoreError::Conflict`, mirroring GitHub's
    /// HTTP 422 response when a branch already exists.
    ///
    /// # Parameters
    /// - `owner`: Repository owner
    /// - `name`: Repository name
    /// - `branches`: List of existing branch names
    ///
    /// # Returns
    /// Self for method chaining
    #[must_use]
    pub fn with_branches(mut self, owner: &str, name: &str, branches: Vec<String>) -> Self {
        let key = format!("{owner}/{name}");
        self.branches.insert(key, branches);
        self
    }

    /// Pre-populate the mock with labels for a specific PR/issue number.
    ///
    /// These labels are returned by `list_pr_labels` and are also used by
    /// `search_pull_requests` to support `label:NAME` queries.
    ///
    /// The key is formatted as `"{owner}/{repo}/{issue_number}"` so that
    /// labels can be scoped to a specific repository.
    #[must_use]
    pub fn with_pr_labels(
        self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        labels: Vec<Label>,
    ) -> Self {
        let key = format!("{owner}/{repo}/{issue_number}");
        self.pr_labels.blocking_write().insert(key, labels);
        self
    }

    /// Configure the collaborator permission returned by
    /// `get_collaborator_permission` for any username.
    ///
    /// Defaults to `CollaboratorPermission::Write` when not set.
    #[must_use]
    pub fn with_collaborator_permission(mut self, permission: CollaboratorPermission) -> Self {
        self.collaborator_permission = Some(permission);
        self
    }

    /// Configure the bot login returned by `get_app_bot_login`
    /// (for example `"my-regent[bot]"`). Defaults to `"release-regent[bot]"`.
    #[must_use]
    pub fn with_app_bot_login(mut self, login: &str) -> Self {
        self.app_bot_login = Some(login.to_string());
        self
    }

    /// Configure a named method to return an error.
    ///
    /// This takes precedence over global failure simulation and lets tests
    /// simulate partial failures (e.g. only `remove_label` fails while other
    /// calls succeed).
    ///
    /// `method_name` must match the method name string used internally, e.g.
    /// `"add_labels"`, `"remove_label"`, `"list_pr_labels"`.
    #[must_use]
    pub fn with_method_error(mut self, method_name: &str, error_message: &str) -> Self {
        self.method_errors
            .insert(method_name.to_string(), error_message.to_string());
        self
    }

    /// Pre-populate the mock with comments for a specific issue/PR.
    ///
    /// These comments are returned by `list_issue_comments`.
    /// The key is formatted as `"{owner}/{repo}/{issue_number}"`.
    #[must_use]
    pub fn with_issue_comments(
        self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        comments: Vec<IssueComment>,
    ) -> Self {
        let key = format!("{owner}/{repo}/{issue_number}");
        self.issue_comments.blocking_write().insert(key, comments);
        self
    }

    /// Return all recorded `list_issue_comments` calls.
    ///
    /// Each element is `(owner, repo, issue_number)`.
    pub async fn list_issue_comments_calls(&self) -> Vec<(String, String, u64)> {
        self.list_issue_comments_calls.read().await.clone()
    }

    /// Return all recorded `update_issue_comment` calls.
    ///
    /// Each element is `(owner, repo, comment_id, body)`.
    pub async fn update_issue_comment_calls(&self) -> Vec<(String, String, u64, String)> {
        self.update_issue_comment_calls.read().await.clone()
    }
}

impl Default for MockGitHubOperations {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for MockGitHubOperations {
    /// Clone by sharing all `Arc`-wrapped state (call history, labels, file responses,
    /// etc.) so that clone and original observe the same calls.  Non-`Arc` fields
    /// (`repositories`, `commits`, etc.) are deep-copied, matching the behaviour of
    /// [`scoped_to`](`MockGitHubOperations::scoped_to`).
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            next_id: Arc::clone(&self.next_id),
            next_sha: Arc::clone(&self.next_sha),
            repositories: self.repositories.clone(),
            commits: self.commits.clone(),
            pull_requests: self.pull_requests.clone(),
            tags: self.tags.clone(),
            releases: self.releases.clone(),
            branches: self.branches.clone(),
            pr_labels: Arc::clone(&self.pr_labels),
            collaborator_permission: self.collaborator_permission.clone(),
            app_bot_login: self.app_bot_login.clone(),
            method_errors: self.method_errors.clone(),
            upsert_file_calls: Arc::clone(&self.upsert_file_calls),
            get_file_content_calls: Arc::clone(&self.get_file_content_calls),
            get_file_content_responses: Arc::clone(&self.get_file_content_responses),
            batch_commit_files_calls: Arc::clone(&self.batch_commit_files_calls),
            batch_commit_files_rebased_calls: Arc::clone(&self.batch_commit_files_rebased_calls),
            issue_comments: Arc::clone(&self.issue_comments),
            list_issue_comments_calls: Arc::clone(&self.list_issue_comments_calls),
            update_issue_comment_calls: Arc::clone(&self.update_issue_comment_calls),
            issues: Arc::clone(&self.issues),
            create_issue_calls: Arc::clone(&self.create_issue_calls),
            list_issues_calls: Arc::clone(&self.list_issues_calls),
        }
    }
}

impl MockGitHubOperations {
    /// Generate a sequential mock ID for created resources (PRs, releases, etc.).
    ///
    /// Uses a dedicated per-instance atomic counter so tests can predict the
    /// sequence: first created PR gets number 1, the second gets 2, and so on.
    fn generate_mock_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Generate a deterministic mock commit SHA for created resources.
    ///
    /// Uses a separate per-instance counter from `generate_mock_id`, so calling
    /// `create_pull_request` (which requires two SHAs) does not disturb the ID
    /// sequence. The SHA counter starts at 1 and increments by 1 per call.
    fn generate_mock_sha(&self) -> String {
        let id = self.next_sha.fetch_add(1, Ordering::SeqCst);
        format!("{id:040x}")
    }
}

/// Convert a `github_operations::Tag` to a `git_operations::GitTag`.
fn github_tag_to_git_tag(tag: &Tag) -> GitTag {
    GitTag {
        name: tag.name.clone(),
        target_sha: tag.commit_sha.clone(),
        tag_type: if tag.message.is_some() {
            GitTagType::Annotated
        } else {
            GitTagType::Lightweight
        },
        message: tag.message.clone(),
        tagger: tag
            .tagger
            .as_ref()
            .map(|t| release_regent_core::traits::git_operations::GitUser {
                name: t.name.clone(),
                email: t.email.clone(),
                login: t.login.clone(),
            }),
        created_at: tag.created_at,
    }
}

#[async_trait]
impl GitHubOperations for MockGitHubOperations {
    async fn create_pull_request(
        &self,
        owner: &str,
        repo: &str,
        params: CreatePullRequestParams,
    ) -> CoreResult<PullRequest> {
        let method = "create_pull_request";
        let params_str = format!("owner={owner}, repo={repo}, title={}", params.title);

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let now = chrono::Utc::now();
        let stub_repo = Repository {
            id: 1,
            name: repo.to_string(),
            full_name: format!("{owner}/{repo}"),
            owner: owner.to_string(),
            description: None,
            private: false,
            default_branch: "main".to_string(),
            clone_url: format!("https://github.com/{owner}/{repo}.git"),
            ssh_url: format!("git@github.com:{owner}/{repo}.git"),
            homepage: None,
        };
        let pr = PullRequest {
            number: self.generate_mock_id(),
            title: params.title,
            body: params.body,
            state: if params.draft {
                "draft".to_string()
            } else {
                "open".to_string()
            },
            draft: params.draft,
            created_at: now,
            updated_at: now,
            merged_at: None,
            user: release_regent_core::traits::github_operations::GitUser {
                name: "mock-user".to_string(),
                email: "mock@users.noreply.github.com".to_string(),
                login: Some("mock-user".to_string()),
            },
            head: PullRequestBranch {
                ref_name: params.head,
                sha: self.generate_mock_sha(),
                repo: stub_repo.clone(),
            },
            base: PullRequestBranch {
                ref_name: params.base,
                sha: self.generate_mock_sha(),
                repo: stub_repo,
            },
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(pr)
    }

    async fn create_release(
        &self,
        owner: &str,
        repo: &str,
        params: CreateReleaseParams,
    ) -> CoreResult<Release> {
        let method = "create_release";
        let params_str = format!("owner={owner}, repo={repo}, tag={}", params.tag_name);

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let now = chrono::Utc::now();
        let release = Release {
            id: self.generate_mock_id(),
            tag_name: params.tag_name,
            target_commitish: params
                .target_commitish
                .unwrap_or_else(|| "main".to_string()),
            name: params.name,
            body: params.body,
            draft: params.draft,
            prerelease: params.prerelease,
            created_at: now,
            published_at: if params.draft { None } else { Some(now) },
            author: release_regent_core::traits::github_operations::GitUser {
                name: "mock-user".to_string(),
                email: "mock@users.noreply.github.com".to_string(),
                login: Some("mock-user".to_string()),
            },
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(release)
    }

    async fn create_tag(
        &self,
        owner: &str,
        repo: &str,
        tag_name: &str,
        commit_sha: &str,
        message: Option<String>,
        tagger: Option<release_regent_core::traits::github_operations::GitUser>,
    ) -> CoreResult<Tag> {
        let method = "create_tag";
        let params_str = format!("owner={owner}, repo={repo}, tag={tag_name}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let tag = Tag {
            name: tag_name.to_string(),
            commit_sha: commit_sha.to_string(),
            message,
            tagger,
            created_at: Some(chrono::Utc::now()),
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(tag)
    }

    async fn get_latest_release(&self, owner: &str, repo: &str) -> CoreResult<Option<Release>> {
        let method = "get_latest_release";
        let params_str = format!("owner={owner}, repo={repo}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let latest = self.releases.get(&key).and_then(|releases| {
            releases
                .iter()
                .filter(|r| !r.draft && !r.prerelease)
                .max_by_key(|r| r.created_at)
                .cloned()
        });

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(latest)
    }

    async fn get_pull_request(
        &self,
        owner: &str,
        repo: &str,
        pr_number: u64,
    ) -> CoreResult<PullRequest> {
        let method = "get_pull_request";
        let params_str = format!("owner={owner}, repo={repo}, pr={pr_number}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let pr = self
            .pull_requests
            .get(&key)
            .and_then(|prs| prs.iter().find(|pr| pr.number == pr_number).cloned());

        let Some(pr) = pr else {
            self.record_call(
                method,
                &params_str,
                CallResult::Error(format!("PR #{pr_number} not found")),
            )
            .await;
            return Err(CoreError::not_found(format!("PR #{pr_number} not found")));
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(pr)
    }

    async fn get_release_by_tag(&self, owner: &str, repo: &str, tag: &str) -> CoreResult<Release> {
        let method = "get_release_by_tag";
        let params_str = format!("owner={owner}, repo={repo}, tag={tag}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let release = self
            .releases
            .get(&key)
            .and_then(|releases| releases.iter().find(|r| r.tag_name == tag).cloned());

        let Some(release) = release else {
            self.record_call(
                method,
                &params_str,
                CallResult::Error(format!("release for tag '{tag}' not found")),
            )
            .await;
            return Err(CoreError::not_found(format!(
                "release for tag '{tag}' not found"
            )));
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(release)
    }

    async fn list_releases(
        &self,
        owner: &str,
        repo: &str,
        _per_page: Option<u8>,
        _page: Option<u32>,
    ) -> CoreResult<Vec<Release>> {
        let method = "list_releases";
        let params_str = format!("owner={owner}, repo={repo}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let releases = self.releases.get(&key).cloned().unwrap_or_default();

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(releases)
    }

    async fn update_pull_request(
        &self,
        owner: &str,
        repo: &str,
        pr_number: u64,
        title: Option<String>,
        body: Option<String>,
        state: Option<String>,
    ) -> CoreResult<PullRequest> {
        let method = "update_pull_request";
        let params_str = format!("owner={owner}, repo={repo}, pr={pr_number}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let pr = self
            .pull_requests
            .get(&key)
            .and_then(|prs| prs.iter().find(|pr| pr.number == pr_number).cloned());

        let Some(mut updated) = pr else {
            self.record_call(
                method,
                &params_str,
                CallResult::Error(format!("PR #{pr_number} not found")),
            )
            .await;
            return Err(CoreError::not_found(format!("PR #{pr_number} not found")));
        };

        if let Some(t) = title {
            updated.title = t;
        }
        if let Some(b) = body {
            updated.body = Some(b);
        }
        if let Some(s) = state {
            updated.state = s;
        }
        updated.updated_at = chrono::Utc::now();

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(updated)
    }

    async fn update_release(
        &self,
        owner: &str,
        repo: &str,
        release_id: u64,
        params: UpdateReleaseParams,
    ) -> CoreResult<Release> {
        let method = "update_release";
        let params_str = format!("owner={owner}, repo={repo}, id={release_id}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let release = self
            .releases
            .get(&key)
            .and_then(|releases| releases.iter().find(|r| r.id == release_id).cloned());

        let Some(mut updated) = release else {
            self.record_call(
                method,
                &params_str,
                CallResult::Error(format!("release #{release_id} not found")),
            )
            .await;
            return Err(CoreError::not_found(format!(
                "release #{release_id} not found"
            )));
        };

        if let Some(b) = params.body {
            updated.body = Some(b);
        }
        if let Some(n) = params.name {
            updated.name = Some(n);
        }
        if let Some(d) = params.draft {
            updated.draft = d;
        }
        if let Some(p) = params.prerelease {
            updated.prerelease = p;
        }

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(updated)
    }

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
        let method = "list_pull_requests";
        let params_str = format!("owner={owner}, repo={repo}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let state_filter = state.unwrap_or("open").to_string();
        let head_filter = head.map(std::string::ToString::to_string);
        let base_filter = base.map(std::string::ToString::to_string);

        let key = format!("{owner}/{repo}");
        let prs = self.pull_requests.get(&key).cloned().unwrap_or_default();

        let filtered: Vec<PullRequest> = prs
            .into_iter()
            .filter(|pr| state_filter == "all" || pr.state == state_filter)
            .filter(|pr| {
                head_filter
                    .as_deref()
                    .map_or(true, |h| pr.head.ref_name == h)
            })
            .filter(|pr| {
                base_filter
                    .as_deref()
                    .map_or(true, |b| pr.base.ref_name == b)
            })
            .collect();

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(filtered)
    }

    async fn search_pull_requests(
        &self,
        owner: &str,
        repo: &str,
        query: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        let method = "search_pull_requests";
        let params_str = format!("owner={owner}, repo={repo}, query={query}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let mut state_filter: Option<String> = None;
        let mut head_filter: Option<String> = None;
        let mut base_filter: Option<String> = None;
        let mut label_filter: Option<String> = None;

        for token in query.split_whitespace() {
            if let Some(s) = token.strip_prefix("is:") {
                state_filter = Some(s.to_string());
            } else if let Some(h) = token.strip_prefix("head:") {
                head_filter = Some(h.to_string());
            } else if let Some(b) = token.strip_prefix("base:") {
                base_filter = Some(b.to_string());
            } else if let Some(l) = token.strip_prefix("label:") {
                label_filter = Some(l.to_string());
            }
        }

        let key = format!("{owner}/{repo}");
        let prs = self.pull_requests.get(&key).cloned().unwrap_or_default();

        let filtered: Vec<PullRequest> = prs
            .into_iter()
            .filter(|pr| {
                state_filter.as_ref().map_or(true, |s| match s.as_str() {
                    "open" => pr.state == "open",
                    "closed" => pr.state == "closed",
                    "merged" => pr.merged_at.is_some(),
                    _ => true,
                })
            })
            .filter(|pr| {
                head_filter.as_ref().map_or(true, |h| {
                    if let Some(prefix) = h.strip_suffix('*') {
                        pr.head.ref_name.starts_with(prefix)
                    } else {
                        pr.head.ref_name == *h
                    }
                })
            })
            .filter(|pr| {
                base_filter
                    .as_ref()
                    .map_or(true, |b| pr.base.ref_name == *b)
            })
            .filter(|pr| {
                label_filter.as_ref().map_or(true, |l| {
                    let key = format!("{owner}/{repo}/{}", pr.number);
                    // blocking_read() is safe here: this mock is test-only and
                    // no concurrent writer can be active inside a synchronous
                    // iterator closure.
                    let map = self.pr_labels.blocking_read();
                    map.get(&key)
                        .is_some_and(|labels| labels.iter().any(|lbl| lbl.name == *l))
                })
            })
            .collect();

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(filtered)
    }

    async fn create_branch(
        &self,
        owner: &str,
        repo: &str,
        branch_name: &str,
        sha: &str,
    ) -> CoreResult<()> {
        let method = "create_branch";
        let params_str = format!("owner={owner}, repo={repo}, branch={branch_name}, sha={sha}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        // Mirror GitHub's HTTP 422 behaviour: return Conflict if name already exists.
        let already_exists = self
            .branches
            .get(&key)
            .map_or(false, |bs| bs.iter().any(|b| b == branch_name));

        if already_exists {
            let err = CoreError::conflict(format!("branch '{branch_name}' already exists"));
            self.record_call(method, &params_str, CallResult::Error(err.to_string()))
                .await;
            return Err(err);
        }

        // We can't mutate self here (shared ref), so we just record success.
        // Tests that need to verify branch state should use `with_branches()` setup
        // or track calls by inspecting call history.
        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn delete_branch(&self, owner: &str, repo: &str, branch_name: &str) -> CoreResult<()> {
        let method = "delete_branch";
        let params_str = format!("owner={owner}, repo={repo}, branch={branch_name}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn force_update_branch(
        &self,
        owner: &str,
        repo: &str,
        branch_name: &str,
        sha: &str,
    ) -> CoreResult<()> {
        let method = "force_update_branch";
        let params_str = format!("owner={owner}, repo={repo}, branch={branch_name}, sha={sha}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn create_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        body: &str,
    ) -> CoreResult<()> {
        let method = "create_issue_comment";
        let params_str = format!(
            "owner={owner}, repo={repo}, issue={issue_number}, body_len={}",
            body.len()
        );

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn create_issue(
        &self,
        owner: &str,
        repo: &str,
        params: CreateIssueParams,
    ) -> CoreResult<Issue> {
        let method = "create_issue";
        let params_str = format!("owner={owner}, repo={repo}, title={}", params.title);

        self.check_quota().await?;
        self.simulate_latency().await;

        if params.title.trim().is_empty() {
            let error = CoreError::invalid_input("title", "title must not be empty");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let number = self.generate_mock_id();
        let issue = Issue {
            number,
            title: params.title.clone(),
            body: params.body.clone(),
            state: "open".to_string(),
            labels: params
                .labels
                .iter()
                .map(|name| Label {
                    id: 0,
                    name: name.clone(),
                    color: "ededed".to_string(),
                    description: None,
                })
                .collect(),
            html_url: format!("https://github.com/{owner}/{repo}/issues/{number}"),
        };

        let key = format!("{owner}/{repo}");
        self.issues
            .write()
            .await
            .entry(key)
            .or_default()
            .push(issue.clone());

        self.create_issue_calls
            .write()
            .await
            .push((owner.to_string(), repo.to_string(), params));

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(issue)
    }

    async fn get_collaborator_permission(
        &self,
        owner: &str,
        repo: &str,
        username: &str,
    ) -> CoreResult<CollaboratorPermission> {
        let method = "get_collaborator_permission";
        let params_str = format!("owner={owner}, repo={repo}, username={username}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(self
            .collaborator_permission
            .clone()
            .unwrap_or(CollaboratorPermission::Write))
    }

    async fn add_labels(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        labels: &[&str],
    ) -> CoreResult<()> {
        let method = "add_labels";
        let params_str =
            format!("owner={owner}, repo={repo}, issue={issue_number}, labels={labels:?}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}/{issue_number}");
        {
            let mut map = self.pr_labels.write().await;
            let entry = map.entry(key).or_default();
            for label_name in labels {
                // Avoid duplicates — match GitHub's idempotent behaviour.
                if !entry.iter().any(|l| l.name == *label_name) {
                    entry.push(Label {
                        id: 0,
                        name: (*label_name).to_string(),
                        color: String::new(),
                        description: None,
                    });
                }
            }
        }

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn remove_label(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        label_name: &str,
    ) -> CoreResult<()> {
        let method = "remove_label";
        let params_str =
            format!("owner={owner}, repo={repo}, issue={issue_number}, label={label_name}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}/{issue_number}");
        {
            let mut map = self.pr_labels.write().await;
            if let Some(entry) = map.get_mut(&key) {
                entry.retain(|l| l.name != label_name);
            }
        }

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn list_pr_labels(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
    ) -> CoreResult<Vec<Label>> {
        let method = "list_pr_labels";
        let params_str = format!("owner={owner}, repo={repo}, issue={issue_number}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}/{issue_number}");
        let labels = self
            .pr_labels
            .read()
            .await
            .get(&key)
            .cloned()
            .unwrap_or_default();

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(labels)
    }

    async fn list_pull_requests_for_commit(
        &self,
        _owner: &str,
        _repo: &str,
        _commit_sha: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        Ok(vec![])
    }

    async fn list_issue_comments(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
    ) -> CoreResult<Vec<IssueComment>> {
        let method = "list_issue_comments";
        let params_str = format!("owner={owner}, repo={repo}, issue={issue_number}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}/{issue_number}");
        let comments = self
            .issue_comments
            .read()
            .await
            .get(&key)
            .cloned()
            .unwrap_or_default();

        self.list_issue_comments_calls.write().await.push((
            owner.to_string(),
            repo.to_string(),
            issue_number,
        ));
        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(comments)
    }

    async fn list_issues(
        &self,
        owner: &str,
        repo: &str,
        options: ListIssuesOptions,
    ) -> CoreResult<Vec<Issue>> {
        let method = "list_issues";
        let params_str = format!(
            "owner={owner}, repo={repo}, state={:?}, labels={:?}",
            options.state, options.labels
        );

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let issues = self
            .issues
            .read()
            .await
            .get(&key)
            .cloned()
            .unwrap_or_default();

        let filtered: Vec<Issue> = issues
            .into_iter()
            .filter(|issue| match options.state {
                IssueState::All => true,
                IssueState::Open => issue.state == "open",
                IssueState::Closed => issue.state == "closed",
            })
            .filter(|issue| {
                options.labels.is_empty()
                    || options
                        .labels
                        .iter()
                        .all(|wanted| issue.labels.iter().any(|l| &l.name == wanted))
            })
            .collect();

        self.list_issues_calls
            .write()
            .await
            .push((owner.to_string(), repo.to_string(), options));
        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(filtered)
    }

    async fn update_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        comment_id: u64,
        body: &str,
    ) -> CoreResult<()> {
        let method = "update_issue_comment";
        let params_str = format!(
            "owner={owner}, repo={repo}, comment_id={comment_id}, body_len={}",
            body.len()
        );

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        self.update_issue_comment_calls.write().await.push((
            owner.to_string(),
            repo.to_string(),
            comment_id,
            body.to_string(),
        ));
        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn get_app_bot_login(&self) -> CoreResult<String> {
        let method = "get_app_bot_login";
        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, "", CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }
        let login = self
            .app_bot_login
            .clone()
            .unwrap_or_else(|| "release-regent[bot]".to_string());
        self.record_call(method, "", CallResult::Success).await;
        Ok(login)
    }

    async fn get_installation_id_for_repo(&self, _owner: &str, _repo: &str) -> CoreResult<u64> {
        if let Some(msg) = self.method_errors.get("get_installation_id_for_repo") {
            return Err(CoreError::not_found(msg.clone()));
        }
        Ok(0)
    }

    fn scoped_to(&self, _installation_id: u64) -> Self {
        // Shares Arc-based state (call history, labels, etc.) so tests can
        // observe calls made through the scoped client.
        Self {
            state: Arc::clone(&self.state),
            next_id: Arc::clone(&self.next_id),
            next_sha: Arc::clone(&self.next_sha),
            repositories: self.repositories.clone(),
            commits: self.commits.clone(),
            pull_requests: self.pull_requests.clone(),
            tags: self.tags.clone(),
            releases: self.releases.clone(),
            branches: self.branches.clone(),
            pr_labels: Arc::clone(&self.pr_labels),
            collaborator_permission: self.collaborator_permission.clone(),
            app_bot_login: self.app_bot_login.clone(),
            method_errors: self.method_errors.clone(),
            upsert_file_calls: Arc::clone(&self.upsert_file_calls),
            get_file_content_calls: Arc::clone(&self.get_file_content_calls),
            get_file_content_responses: Arc::clone(&self.get_file_content_responses),
            batch_commit_files_calls: Arc::clone(&self.batch_commit_files_calls),
            batch_commit_files_rebased_calls: Arc::clone(&self.batch_commit_files_rebased_calls),
            issue_comments: Arc::clone(&self.issue_comments),
            list_issue_comments_calls: Arc::clone(&self.list_issue_comments_calls),
            update_issue_comment_calls: Arc::clone(&self.update_issue_comment_calls),
            issues: Arc::clone(&self.issues),
            create_issue_calls: Arc::clone(&self.create_issue_calls),
            list_issues_calls: Arc::clone(&self.list_issues_calls),
        }
    }

    async fn upsert_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        commit_message: &str,
        content: &str,
        branch: &str,
    ) -> CoreResult<()> {
        let method = "upsert_file";
        let params_str = format!("owner={owner}, repo={repo}, path={path}, branch={branch}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        self.upsert_file_calls.write().await.push((
            owner.to_string(),
            repo.to_string(),
            path.to_string(),
            commit_message.to_string(),
            content.to_string(),
            branch.to_string(),
        ));

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn get_file_content(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
    ) -> CoreResult<Option<String>> {
        let method = "get_file_content";
        let params_str = format!("owner={owner}, repo={repo}, path={path}, branch={branch}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        self.get_file_content_calls.write().await.push((
            owner.to_string(),
            repo.to_string(),
            path.to_string(),
            branch.to_string(),
        ));

        let key = (
            owner.to_string(),
            repo.to_string(),
            path.to_string(),
            branch.to_string(),
        );
        let response = self
            .get_file_content_responses
            .read()
            .await
            .get(&key)
            .cloned();

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(response.unwrap_or(None))
    }

    async fn batch_commit_files(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        files: &[release_regent_core::traits::github_operations::FileUpdate],
        message: &str,
    ) -> CoreResult<()> {
        let method = "batch_commit_files";
        let params_str = format!(
            "owner={owner}, repo={repo}, branch={branch}, files={}",
            files.len()
        );

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let file_paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
        self.batch_commit_files_calls.write().await.push((
            owner.to_string(),
            repo.to_string(),
            branch.to_string(),
            file_paths,
            message.to_string(),
        ));

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }

    async fn batch_commit_files_rebased(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        files: &[release_regent_core::traits::github_operations::FileUpdate],
        message: &str,
        parent_sha: &str,
    ) -> CoreResult<()> {
        let method = "batch_commit_files_rebased";
        let params_str = format!(
            "owner={owner}, repo={repo}, branch={branch}, files={}, parent_sha={parent_sha}",
            files.len()
        );

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        if let Some(msg) = self.method_errors.get(method) {
            let error = CoreError::network(msg.clone());
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let file_paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
        self.batch_commit_files_rebased_calls.write().await.push((
            owner.to_string(),
            repo.to_string(),
            branch.to_string(),
            file_paths,
            message.to_string(),
            parent_sha.to_string(),
        ));

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(())
    }
}

/// `GitOperations` implementation for `MockGitHubOperations`
#[async_trait]
impl GitOperations for MockGitHubOperations {
    async fn get_commits_between(
        &self,
        owner: &str,
        repo: &str,
        _base: &str,
        _head: &str,
        _options: GetCommitsOptions,
    ) -> CoreResult<Vec<GitCommit>> {
        let method = "get_commits_between";
        let params_str = format!("owner={owner}, repo={repo}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let commits = self.commits.get(&key).cloned().unwrap_or_default();
        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(commits)
    }

    async fn get_commit(&self, owner: &str, repo: &str, commit_sha: &str) -> CoreResult<GitCommit> {
        let method = "get_commit";
        let params_str = format!("owner={owner}, repo={repo}, sha={commit_sha}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let commit = self
            .commits
            .get(&key)
            .and_then(|commits| commits.iter().find(|c| c.sha == commit_sha).cloned());

        let Some(commit) = commit else {
            self.record_call(
                method,
                &params_str,
                CallResult::Error(format!("commit '{commit_sha}' not found")),
            )
            .await;
            return Err(CoreError::not_found(format!(
                "commit '{commit_sha}' not found"
            )));
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(commit)
    }

    async fn list_tags(
        &self,
        owner: &str,
        repo: &str,
        _options: ListTagsOptions,
    ) -> CoreResult<Vec<GitTag>> {
        let method = "list_tags";
        let params_str = format!("owner={owner}, repo={repo}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let git_tags: Vec<GitTag> = self
            .tags
            .get(&key)
            .map(|tags| tags.iter().map(github_tag_to_git_tag).collect())
            .unwrap_or_default();

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(git_tags)
    }

    async fn get_tag(&self, owner: &str, repo: &str, tag_name: &str) -> CoreResult<GitTag> {
        let method = "get_tag";
        let params_str = format!("owner={owner}, repo={repo}, tag={tag_name}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let git_tag = self
            .tags
            .get(&key)
            .and_then(|tags| tags.iter().find(|t| t.name == tag_name))
            .map(github_tag_to_git_tag);

        let Some(git_tag) = git_tag else {
            self.record_call(
                method,
                &params_str,
                CallResult::Error(format!("tag '{tag_name}' not found")),
            )
            .await;
            return Err(CoreError::not_found(format!("tag '{tag_name}' not found")));
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(git_tag)
    }

    async fn tag_exists(&self, owner: &str, repo: &str, tag_name: &str) -> CoreResult<bool> {
        let method = "tag_exists";
        let params_str = format!("owner={owner}, repo={repo}, tag={tag_name}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let exists = self
            .tags
            .get(&key)
            .map_or(false, |tags| tags.iter().any(|t| t.name == tag_name));

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(exists)
    }

    async fn get_head_commit(
        &self,
        owner: &str,
        repo: &str,
        _branch_name: Option<&str>,
    ) -> CoreResult<GitCommit> {
        let method = "get_head_commit";
        let params_str = format!("owner={owner}, repo={repo}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let commit = self
            .commits
            .get(&key)
            .and_then(|commits| commits.first().cloned());

        let Some(commit) = commit else {
            self.record_call(
                method,
                &params_str,
                CallResult::Error("head commit not found".to_string()),
            )
            .await;
            return Err(CoreError::not_found("head commit not found"));
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(commit)
    }

    async fn get_repository_info(&self, owner: &str, repo: &str) -> CoreResult<GitRepository> {
        let method = "get_repository_info";
        let params_str = format!("owner={owner}, repo={repo}");

        self.check_quota().await?;
        self.simulate_latency().await;

        if self.should_simulate_failure().await {
            let error = CoreError::network("Simulated GitHub API error");
            self.record_call(method, &params_str, CallResult::Error(error.to_string()))
                .await;
            return Err(error);
        }

        let key = format!("{owner}/{repo}");
        let Some(repository) = self.repositories.get(&key) else {
            self.record_call(
                method,
                &params_str,
                CallResult::Error("repository not found".to_string()),
            )
            .await;
            return Err(CoreError::not_found(format!("{owner}/{repo} not found")));
        };

        self.record_call(method, &params_str, CallResult::Success)
            .await;
        Ok(GitRepository {
            name: repository.name.clone(),
            owner: repository.owner.clone(),
            full_name: repository.full_name.clone(),
            default_branch: repository.default_branch.clone(),
            clone_url: repository.clone_url.clone(),
            ssh_url: repository.ssh_url.clone(),
            private: repository.private,
            description: repository.description.clone(),
        })
    }
}

#[cfg(test)]
#[path = "github_operations_tests.rs"]
mod tests;
