//! GitHub API operations trait
//!
//! This trait defines the contract for all GitHub API interactions required
//! by Release Regent. It extends the core `GitOperations` trait with GitHub-specific
//! functionality like pull requests, releases, and GitHub-specific metadata.

use super::git_operations::GitOperations;
use crate::CoreResult;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A single file path and content pair used by [`GitHubOperations::batch_commit_files`].
#[derive(Debug, Clone)]
pub struct FileUpdate {
    /// Repo-relative file path (e.g. `"Cargo.toml"`, `"package.json"`).
    pub path: String,
    /// Full UTF-8 file content to write.
    pub content: String,
}

/// GitHub API operations contract
///
/// This trait extends `GitOperations` with GitHub-specific functionality including
/// pull requests, releases, and GitHub's enhanced metadata and collaboration features.
///
/// It composes the core Git operations to provide a complete GitHub API interface
/// while maintaining clear separation between Git operations and platform features.
///
/// # Architecture
///
/// ```text
/// GitHubOperations
///       ↓ extends
/// GitOperations (core Git functionality)
/// ```
///
/// Version calculators should depend on `GitOperations` for commit access,
/// while release management depends on `GitHubOperations` for PR and release creation.
///
/// # Error Handling
///
/// All methods return `CoreResult<T>` and must properly map GitHub API errors
/// to `CoreError` variants. Common error scenarios include:
/// - Authentication failures
/// - Rate limiting
/// - Network timeouts
/// - Resource not found
/// - Insufficient permissions
///
/// # Rate Limiting
///
/// Implementations should handle GitHub's rate limiting automatically,
/// including proper backoff strategies and retry logic.
///
/// # Authentication
///
/// This trait assumes proper authentication has been established.
/// The authentication mechanism is implementation-specific.
#[async_trait]
pub trait GitHubOperations: GitOperations + Send + Sync {
    /// Add one or more labels to an issue or pull request.
    ///
    /// The operation is idempotent: if a label is already present on the
    /// issue/PR it is **not** added a second time and no error is returned.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `issue_number`: Issue or pull request number
    /// - `labels`: Slice of label name strings to add
    ///
    /// # Returns
    /// `Ok(())` on success (whether or not labels were already present).
    ///
    /// # Errors
    /// - `CoreError::NotFound` — the issue/PR does not exist
    /// - `CoreError::GitHub` — the API call failed for any other reason
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// github.add_labels("owner", "repo", 42, &["rr:override-major"]).await?;
    /// ```
    async fn add_labels(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        labels: &[&str],
    ) -> CoreResult<()>;

    /// Create a new branch pointing to the given commit SHA
    ///
    /// Creates a new Git branch (ref) in the repository at the specified commit.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `branch_name`: Name of the new branch (without `refs/heads/` prefix)
    /// - `sha`: Commit SHA the branch should initially point to
    ///
    /// # Returns
    /// `Ok(())` on success
    ///
    /// # Errors
    /// - `CoreError::Conflict` - A branch with this name already exists (HTTP 422)
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid branch name or SHA
    async fn create_branch(
        &self,
        owner: &str,
        repo: &str,
        branch_name: &str,
        sha: &str,
    ) -> CoreResult<()>;

    /// Post a comment on an issue or pull request
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `issue_number`: Issue or pull request number to comment on
    /// - `body`: Comment body (Markdown supported)
    ///
    /// # Returns
    /// `Ok(())` on success
    ///
    /// # Errors
    /// - `CoreError::NotFound` - Issue or PR does not exist
    /// - `CoreError::GitHub` - API communication failed
    async fn create_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        body: &str,
    ) -> CoreResult<()>;

    /// Create a new issue in a repository.
    ///
    /// Used by the GitHub Issue [`crate::notifications`] notification strategy
    /// to open an issue describing a processing error. Callers should first
    /// check [`GitHubOperations::list_issues`] for an existing open issue with
    /// a matching idempotency marker before calling this method, to avoid
    /// creating duplicate issues for the same recurring error.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `params`: Issue creation parameters
    ///
    /// # Returns
    /// The newly created issue.
    ///
    /// # Errors
    /// - `CoreError::InvalidInput` - `params.title` is empty
    /// - `CoreError::GitHub` - API communication failed
    async fn create_issue(
        &self,
        owner: &str,
        repo: &str,
        params: CreateIssueParams,
    ) -> CoreResult<Issue>;

    /// Create a new pull request
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `params`: Pull request creation parameters
    ///
    /// # Returns
    /// Created pull request information
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid branch names or parameters
    /// - `CoreError::NotSupported` - Insufficient permissions
    async fn create_pull_request(
        &self,
        owner: &str,
        repo: &str,
        params: CreatePullRequestParams,
    ) -> CoreResult<PullRequest>;

    /// Create a new release
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `params`: Release creation parameters
    ///
    /// # Returns
    /// Created release information
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid tag name or parameters
    /// - `CoreError::NotSupported` - Tag already exists or insufficient permissions
    async fn create_release(
        &self,
        owner: &str,
        repo: &str,
        params: CreateReleaseParams,
    ) -> CoreResult<Release>;

    /// Create a new tag
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `tag_name`: Name of the tag to create
    /// - `commit_sha`: Commit SHA to tag
    /// - `message`: Tag message for annotated tags (optional)
    /// - `tagger`: Tagger information (optional, defaults to authenticated user)
    ///
    /// # Returns
    /// Created tag information
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid tag name or commit SHA
    /// - `CoreError::NotSupported` - Tag already exists or insufficient permissions
    async fn create_tag(
        &self,
        owner: &str,
        repo: &str,
        tag_name: &str,
        commit_sha: &str,
        message: Option<String>,
        tagger: Option<GitUser>,
    ) -> CoreResult<Tag>;

    /// Delete a branch
    ///
    /// Removes the named branch (ref) from the repository. This is a destructive
    /// operation; the commits remain accessible through other refs or by SHA.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `branch_name`: Name of the branch to delete (without `refs/heads/` prefix)
    ///
    /// # Returns
    /// `Ok(())` on success
    ///
    /// # Errors
    /// - `CoreError::NotFound` - Branch does not exist
    /// - `CoreError::GitHub` - API communication failed
    async fn delete_branch(&self, owner: &str, repo: &str, branch_name: &str) -> CoreResult<()>;

    /// Force-reset an existing branch tip to a specific commit SHA.
    ///
    /// Equivalent to `git push --force origin <sha>:refs/heads/<branch_name>`.
    /// Used to keep the release branch exactly one commit ahead of the base branch
    /// on every changelog update, so the PR always shows a single diff.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `branch_name`: Name of the branch to reset (without `refs/heads/` prefix)
    /// - `sha`: The commit SHA to reset the branch tip to
    ///
    /// # Returns
    /// `Ok(())` on success
    ///
    /// # Errors
    /// - `CoreError::NotFound` - Branch does not exist
    /// - `CoreError::GitHub` - API communication failed
    async fn force_update_branch(
        &self,
        owner: &str,
        repo: &str,
        branch_name: &str,
        sha: &str,
    ) -> CoreResult<()>;

    /// Get the permission level a specific user has on a repository
    ///
    /// Used to authorise PR comment commands: only collaborators with `Write`,
    /// `Maintain`, or `Admin` access may issue commands.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `username`: GitHub login of the user to check
    ///
    /// # Returns
    /// The user's [`CollaboratorPermission`] level
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::NotFound` - User is not a collaborator on the repository
    async fn get_collaborator_permission(
        &self,
        owner: &str,
        repo: &str,
        username: &str,
    ) -> CoreResult<CollaboratorPermission>;

    /// Get the latest release (non-draft, non-prerelease)
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    ///
    /// # Returns
    /// Latest stable release information, or None if no releases exist
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid repository parameters
    async fn get_latest_release(&self, owner: &str, repo: &str) -> CoreResult<Option<Release>>;

    /// Get pull request information
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `pr_number`: Pull request number
    ///
    /// # Returns
    /// Pull request information including status and metadata
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid PR number
    /// - `CoreError::NotSupported` - PR not found
    async fn get_pull_request(
        &self,
        owner: &str,
        repo: &str,
        pr_number: u64,
    ) -> CoreResult<PullRequest>;

    /// Get release information by tag name
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `tag`: Tag name to find release for
    ///
    /// # Returns
    /// Release information if found
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid tag name
    /// - `CoreError::NotSupported` - Release not found
    async fn get_release_by_tag(&self, owner: &str, repo: &str, tag: &str) -> CoreResult<Release>;

    /// List all labels currently applied to an issue or pull request.
    ///
    /// Returns an empty vector when no labels are present.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `issue_number`: Issue or pull request number
    ///
    /// # Returns
    /// All labels currently applied to the issue/PR.
    ///
    /// # Errors
    /// - `CoreError::NotFound` — the issue/PR does not exist
    /// - `CoreError::GitHub` — the API call failed for any other reason
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// let labels = github.list_pr_labels("owner", "repo", 42).await?;
    /// let has_override = labels.iter().any(|l| l.name == "rr:override-major");
    /// ```
    async fn list_pr_labels(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
    ) -> CoreResult<Vec<Label>>;

    /// List all pull requests associated with a specific commit SHA.
    ///
    /// Used by the `rr:override-*` label historical scan (task #211) to walk
    /// commits since the last release and discover which pull request(s)
    /// introduced them, so their labels can be inspected for an outstanding
    /// bump-override.
    ///
    /// A commit can be associated with more than one pull request (e.g. if it
    /// was cherry-picked, or the same commit reached `main` via more than one
    /// PR). Implementations should return all associated pull requests.
    ///
    /// # Required override
    ///
    /// There is **no default implementation**. Every `GitHubOperations`
    /// implementor must provide this method explicitly. Implementations that
    /// do not need to support the override-floor historical scan (task #211)
    /// may simply return `Ok(vec![])`.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `commit_sha`: The commit SHA to resolve associated pull requests for
    ///
    /// # Returns
    /// All pull requests associated with `commit_sha`, or an empty vector if
    /// none are found.
    ///
    /// # Errors
    /// - `CoreError::GitHub` — the API call failed
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// let prs = github.list_pull_requests_for_commit("owner", "repo", "abc123").await?;
    /// ```
    async fn list_pull_requests_for_commit(
        &self,
        owner: &str,
        repo: &str,
        commit_sha: &str,
    ) -> CoreResult<Vec<PullRequest>>;

    /// List all comments on an issue or pull request.
    ///
    /// Returns comments in creation order (oldest first).
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `issue_number`: Issue or pull request number
    ///
    /// # Returns
    /// All comments on the issue/PR in creation order.
    ///
    /// # Errors
    /// - `CoreError::NotFound` — the issue/PR does not exist
    /// - `CoreError::GitHub` — the API call failed for any other reason
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// let comments = github.list_issue_comments("owner", "repo", 42).await?;
    /// let has_status = comments.iter().any(|c| c.body.contains("<!-- release-regent:pr-status -->"));
    /// ```
    async fn list_issue_comments(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
    ) -> CoreResult<Vec<IssueComment>>;

    /// List issues in a repository, optionally filtered by state and labels.
    ///
    /// Used by the GitHub Issue notification strategy to search for an
    /// existing open issue with a matching idempotency marker before
    /// deciding whether to create a new issue.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `options`: State and label filters
    ///
    /// # Returns
    /// Issues matching the filters.
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    async fn list_issues(
        &self,
        owner: &str,
        repo: &str,
        options: ListIssuesOptions,
    ) -> CoreResult<Vec<Issue>>;

    /// List pull requests in a repository
    ///
    /// Returns pull requests matching the specified filters.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `state`: PR state filter: `"open"`, `"closed"`, or `"all"` (default: `"open"`)
    /// - `head`: Filter by head branch name (optional)
    /// - `base`: Filter by base branch name (optional)
    /// - `per_page`: Number of PRs per page, max 100 (optional)
    /// - `page`: Page number, 1-based (optional)
    ///
    /// # Note on pagination
    ///
    /// Implementations may ignore `per_page` and `page` and instead return a
    /// complete, fully-paginated result set in a single call.  Callers should
    /// not rely on these parameters to page through results themselves.
    ///
    /// # Returns
    /// List of pull requests matching the filters
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid parameters
    #[allow(clippy::too_many_arguments)] // owner/repo + 5 optional filter params is the minimal API surface
    async fn list_pull_requests(
        &self,
        owner: &str,
        repo: &str,
        state: Option<&str>,
        head: Option<&str>,
        base: Option<&str>,
        per_page: Option<u8>,
        page: Option<u32>,
    ) -> CoreResult<Vec<PullRequest>>;

    /// List releases in a repository
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `per_page`: Number of releases per page (max 100)
    /// - `page`: Page number to retrieve (1-based)
    ///
    /// # Returns
    /// List of releases ordered by creation date (newest first)
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid pagination parameters
    async fn list_releases(
        &self,
        owner: &str,
        repo: &str,
        per_page: Option<u8>,
        page: Option<u32>,
    ) -> CoreResult<Vec<Release>>;

    /// Remove a single label from an issue or pull request.
    ///
    /// The operation is idempotent: if the label is not currently applied to
    /// the issue/PR, `Ok(())` is returned (GitHub 404 on the label is treated
    /// as success). A 404 on the *issue/PR itself* is still an error.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `issue_number`: Issue or pull request number
    /// - `label_name`: Name of the label to remove
    ///
    /// # Returns
    /// `Ok(())` on success or when the label was not present.
    ///
    /// # Errors
    /// - `CoreError::NotFound` — the issue/PR does not exist
    /// - `CoreError::GitHub` — the API call failed for any other reason
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// // Idempotent: succeeds even if the label is absent.
    /// github.remove_label("owner", "repo", 42, "rr:override-major").await?;
    /// ```
    async fn remove_label(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        label_name: &str,
    ) -> CoreResult<()>;

    /// Search pull requests using GitHub search query syntax
    ///
    /// Supports a subset of GitHub search qualifiers:
    /// - `is:open` / `is:closed` / `is:merged` — filter by state
    /// - `head:BRANCH` or `head:PREFIX*` — filter by head branch (glob prefix with `*`)
    ///
    /// # Note on supported qualifiers
    ///
    /// The `label:NAME` qualifier documented here is **not yet implemented** in
    /// the current `GitHubClient` implementation.  Passing `label:NAME` in the
    /// query will silently return results without filtering by label.  Track the
    /// implementation gap and add label-based client-side filtering before
    /// relying on this qualifier in production callers.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `query`: Space-separated search qualifiers
    ///
    /// # Returns
    /// List of matching pull requests
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    async fn search_pull_requests(
        &self,
        owner: &str,
        repo: &str,
        query: &str,
    ) -> CoreResult<Vec<PullRequest>>;

    /// Update an existing pull request
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `pr_number`: Pull request number
    /// - `title`: New PR title (optional)
    /// - `body`: New PR body (optional)
    /// - `state`: New PR state ("open" or "closed") (optional)
    ///
    /// # Returns
    /// Updated pull request information
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid parameters
    /// - `CoreError::NotSupported` - PR not found or insufficient permissions
    async fn update_pull_request(
        &self,
        owner: &str,
        repo: &str,
        pr_number: u64,
        title: Option<String>,
        body: Option<String>,
        state: Option<String>,
    ) -> CoreResult<PullRequest>;

    /// Update the body of an existing issue or pull request comment.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `comment_id`: Comment ID (as returned by [`list_issue_comments`])
    /// - `body`: New comment body (Markdown)
    ///
    /// # Returns
    /// `Ok(())` on success
    ///
    /// # Errors
    /// - `CoreError::NotFound` — the comment does not exist
    /// - `CoreError::GitHub` — the API call failed for any other reason
    async fn update_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        comment_id: u64,
        body: &str,
    ) -> CoreResult<()>;

    /// Update an existing release
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `release_id`: Release ID to update
    /// - `params`: Release update parameters
    ///
    /// # Returns
    /// Updated release information
    ///
    /// # Errors
    /// - `CoreError::GitHub` - API communication failed
    /// - `CoreError::InvalidInput` - Invalid release ID or parameters
    /// - `CoreError::NotSupported` - Release not found or insufficient permissions
    async fn update_release(
        &self,
        owner: &str,
        repo: &str,
        release_id: u64,
        params: UpdateReleaseParams,
    ) -> CoreResult<Release>;

    /// Look up the GitHub App installation ID for a specific repository.
    ///
    /// Calls `GET /repos/{owner}/{repo}/installation` using app-level JWT
    /// authentication and returns the numeric installation ID.
    ///
    /// Use this when no installation ID is available in the incoming event
    /// (e.g. queue-sourced events that do not carry the `installation` field).
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::GitHub`] if the API call fails or if the App is not
    /// installed on the repository.
    async fn get_installation_id_for_repo(&self, owner: &str, repo: &str) -> CoreResult<u64>;

    /// Return the login of the App's own bot identity, `"{app-slug}[bot]"`.
    ///
    /// Calls `GET /app` with app-level JWT authentication. Used to verify
    /// that a release PR was authored by this App (#223).
    ///
    /// # Errors
    ///
    /// Returns an error if the API call fails or the response has no slug.
    async fn get_app_bot_login(&self) -> CoreResult<String>;

    /// Create or update a file at the given path on a branch.
    ///
    /// Uses the GitHub Contents API (`PUT /repos/{owner}/{repo}/contents/{path}`)
    /// to commit the file content directly onto the specified branch. If the
    /// file already exists, the current blob SHA is fetched automatically so
    /// the update can succeed without the caller needing to track the previous
    /// content.
    ///
    /// The `content` string is plain UTF-8 text; base64 encoding is handled
    /// internally.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `path`: File path relative to the repository root (e.g. `"CHANGELOG.md"`)
    /// - `commit_message`: Commit message for the change
    /// - `content`: File content as plain UTF-8 text
    /// - `branch`: Branch to commit to
    ///
    /// # Returns
    /// `Ok(())` on success.
    ///
    /// # Errors
    /// - `CoreError::GitHub` — the API call failed
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// github.upsert_file(
    ///     "owner", "repo",
    ///     "CHANGELOG.md",
    ///     "chore(release): update CHANGELOG for v1.2.3",
    ///     "## Changelog\n\n- feat: add thing",
    ///     "release/v1.2.3",
    /// ).await?;
    /// ```
    async fn upsert_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        commit_message: &str,
        content: &str,
        branch: &str,
    ) -> CoreResult<()>;

    /// Return a clone of this client scoped to the given GitHub App installation.
    ///
    /// All subsequent API calls on the returned client will use an installation
    /// access token obtained for `installation_id` rather than the token used
    /// by `self`.  This allows a single top-level client to serve webhooks from
    /// any installation of the GitHub App without re-initialisation.
    ///
    /// Implementations must not make any network calls in this method — the
    /// installation token is obtained lazily on the first API call.
    fn scoped_to(&self, installation_id: u64) -> Self
    where
        Self: Sized;

    /// Retrieve the raw UTF-8 content of a file from a branch.
    ///
    /// Returns `Ok(None)` when the file does not exist (HTTP 404).  Returns
    /// `Err` only for hard API failures (auth, network, invalid path, etc.).
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `path`: File path relative to the repository root
    /// - `branch`: Branch (ref) to read from
    ///
    /// # Errors
    /// - `CoreError::GitHub` — the API call failed for any reason other than 404
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// match github.get_file_content("owner", "repo", "Cargo.toml", "release/v1.2.3").await? {
    ///     Some(content) => println!("File content: {content}"),
    ///     None => println!("File does not exist on this branch"),
    /// }
    /// ```
    async fn get_file_content(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
    ) -> CoreResult<Option<String>>;

    /// Atomically commit multiple file changes to a branch in a single Git commit.
    ///
    /// Uses the GitHub Git Trees API (create blob → create tree → create commit →
    /// update ref) so that all file changes land in exactly one commit regardless
    /// of how many files are included.  The release branch will therefore always
    /// show a single commit on top of the base branch.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `branch`: Branch to commit to (must already exist)
    /// - `files`: Slice of [`FileUpdate`] describing each file path and its new content
    /// - `message`: Commit message for the batch commit
    ///
    /// # Errors
    /// - `CoreError::GitHub` — any step in the Trees/Commits/Refs pipeline failed
    /// - `CoreError::InvalidInput` — `files` is empty
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use release_regent_core::traits::github_operations::FileUpdate;
    ///
    /// github.batch_commit_files(
    ///     "owner", "repo",
    ///     "release/v1.2.3",
    ///     &[
    ///         FileUpdate { path: "CHANGELOG.md".to_string(), content: "## Changelog\n\n- feat: add thing".to_string() },
    ///         FileUpdate { path: "Cargo.toml".to_string(), content: updated_cargo_toml },
    ///     ],
    ///     "chore(release): update manifests for v1.2.3",
    /// ).await?;
    /// ```
    async fn batch_commit_files(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        files: &[FileUpdate],
        message: &str,
    ) -> CoreResult<()>;

    /// Atomically commit multiple file changes to a branch, rebasing onto an
    /// explicit parent commit rather than the current branch HEAD.
    ///
    /// Creates a new commit whose parent is `parent_sha`, then force-updates
    /// the branch ref to that commit.  Because the branch is never set to
    /// `parent_sha` itself, this avoids the race where a temporary
    /// branch == base-branch state causes GitHub to auto-close an open PR
    /// whose head and base become identical.
    ///
    /// ## When to use this instead of [`batch_commit_files`]
    ///
    /// Use `batch_commit_files_rebased` whenever you want to rebase the
    /// release branch onto the latest base-branch tip *and* keep any open PR
    /// alive.  The sequence `force_update_branch(base_sha)` →
    /// `batch_commit_files(…)` is subject to the race described above;
    /// `batch_commit_files_rebased` eliminates it by making the branch
    /// transition atomic at the commit level.
    ///
    /// # Parameters
    /// - `owner`: Repository owner name
    /// - `repo`: Repository name
    /// - `branch`: Branch to update (must already exist)
    /// - `files`: Slice of [`FileUpdate`] describing each file path and its
    ///   new content
    /// - `message`: Commit message for the batch commit
    /// - `parent_sha`: The commit SHA to use as the single parent of the new
    ///   commit.  The branch is force-updated to the new commit after it is
    ///   created, so the branch moves from wherever it currently points to
    ///   exactly one commit ahead of `parent_sha`.
    ///
    /// # Returns
    /// `Ok(())` on success.
    ///
    /// # Errors
    /// - `CoreError::GitHub` — any step in the Trees/Commits/Refs pipeline
    ///   failed
    /// - `CoreError::InvalidInput` — `files` is empty
    ///
    /// # Required override
    ///
    /// There is **no default implementation**.  Every `GitHubOperations` implementor
    /// must provide this method explicitly.  A fallback to [`batch_commit_files`] is
    /// intentionally absent: it would silently restore the race condition where the
    /// branch tip passes through `parent_sha`, causing GitHub to auto-close any open
    /// PR whose head equals the base branch at that moment.
    async fn batch_commit_files_rebased(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        files: &[FileUpdate],
        message: &str,
        parent_sha: &str,
    ) -> CoreResult<()>;
}

// Note: Git commit information is now provided by GitOperations trait
// Use super::git_operations::GitCommit for commit data

/// Parameters for creating a new pull request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePullRequestParams {
    /// Base branch (target)
    pub base: String,
    /// PR body/description
    pub body: Option<String>,
    /// Whether to create as draft
    pub draft: bool,
    /// Head branch (source)
    pub head: String,
    /// Whether maintainers can edit the PR
    pub maintainer_can_modify: bool,
    /// PR title
    pub title: String,
}

/// Parameters for creating a new release
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateReleaseParams {
    /// Release body/notes
    pub body: Option<String>,
    /// Whether this is a draft release
    pub draft: bool,
    /// Whether to generate release notes automatically
    pub generate_release_notes: bool,
    /// Release name/title
    pub name: Option<String>,
    /// Whether this is a pre-release
    pub prerelease: bool,
    /// Tag name for the release
    pub tag_name: String,
    /// Target commit SHA or branch name
    pub target_commitish: Option<String>,
}

/// Git user information (author/committer)
///
/// This is a re-export of [`git_operations::GitUser`], unified so that both
/// the git-operations and GitHub-operations layers share a single type.
pub use crate::traits::git_operations::GitUser;

/// A comment on a GitHub issue or pull request.
///
/// Returned by [`GitHubOperations::list_issue_comments`] for scanning for the
/// Release Regent status marker before deciding whether to create or update.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueComment {
    /// Comment body (Markdown).
    pub body: String,
    /// Comment ID as assigned by GitHub.
    pub id: u64,
    /// GitHub login of the comment author, if available.
    pub user_login: Option<String>,
}

/// Parameters for creating a new issue via [`GitHubOperations::create_issue`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateIssueParams {
    /// Issue title. Must not be empty.
    pub title: String,
    /// Issue body (Markdown supported).
    pub body: Option<String>,
    /// Labels to apply to the new issue.
    pub labels: Vec<String>,
    /// GitHub logins to assign to the new issue.
    pub assignees: Vec<String>,
}

/// Filter options for [`GitHubOperations::list_issues`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListIssuesOptions {
    /// Filter by issue state.
    pub state: IssueState,
    /// Filter to issues carrying all of these labels. An empty vector applies
    /// no label filter.
    pub labels: Vec<String>,
}

/// Issue state filter for [`GitHubOperations::list_issues`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueState {
    /// Only open issues.
    Open,
    /// Only closed issues.
    Closed,
    /// Both open and closed issues.
    All,
}

/// A GitHub issue.
///
/// Returned by [`GitHubOperations::create_issue`] and
/// [`GitHubOperations::list_issues`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    /// Issue number.
    pub number: u64,
    /// Issue title.
    pub title: String,
    /// Issue body (Markdown), if any.
    pub body: Option<String>,
    /// Issue state as returned by the API (e.g. `"open"`, `"closed"`).
    pub state: String,
    /// Labels currently applied to the issue.
    pub labels: Vec<Label>,
    /// Web URL for the issue.
    pub html_url: String,
}

/// A GitHub label applied to an issue or pull request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Label {
    /// Label ID
    pub id: u64,
    /// Label name (e.g. `rr:override-major`)
    pub name: String,
    /// Label colour as a 6-character hex string without the leading `#`
    pub color: String,
    /// Optional human-readable description
    pub description: Option<String>,
}

/// Pull request information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullRequest {
    /// Base branch information
    pub base: PullRequestBranch,
    /// PR body/description
    pub body: Option<String>,
    /// PR creation date
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Whether the PR is a draft
    pub draft: bool,
    /// Head branch information
    pub head: PullRequestBranch,
    /// PR merge date (if merged)
    pub merged_at: Option<chrono::DateTime<chrono::Utc>>,
    /// PR number
    pub number: u64,
    /// PR state (open, closed, merged)
    pub state: String,
    /// PR title
    pub title: String,
    /// PR update date
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// PR author
    pub user: GitUser,
}

/// Pull request branch information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullRequestBranch {
    /// Branch name
    pub ref_name: String,
    /// Repository information (may be different for forks)
    pub repo: Repository,
    /// Commit SHA
    pub sha: String,
}

/// GitHub release information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Release {
    /// Release author
    pub author: GitUser,
    /// Release body/notes
    pub body: Option<String>,
    /// Release creation date
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Whether this is a draft release
    pub draft: bool,
    /// Release ID
    pub id: u64,
    /// Release name/title
    pub name: Option<String>,
    /// Whether this is a pre-release
    pub prerelease: bool,
    /// Release publication date
    pub published_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Release tag name
    pub tag_name: String,
    /// Target commit SHA
    pub target_commitish: String,
}

/// Repository information from GitHub
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repository {
    /// Repository clone URL (HTTPS)
    pub clone_url: String,
    /// Default branch name
    pub default_branch: String,
    /// Repository description
    pub description: Option<String>,
    /// Repository full name (owner/name)
    pub full_name: String,
    /// Repository homepage URL
    pub homepage: Option<String>,
    /// Repository ID
    pub id: u64,
    /// Repository name
    pub name: String,
    /// Repository owner/organization name
    pub owner: String,
    /// Whether the repository is private
    pub private: bool,
    /// Repository SSH URL
    pub ssh_url: String,
}

/// Git tag information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tag {
    /// Commit SHA that the tag points to
    pub commit_sha: String,
    /// Tag creation date
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Tag message (for annotated tags)
    pub message: Option<String>,
    /// Tag name
    pub name: String,
    /// Tag author information
    pub tagger: Option<GitUser>,
}

/// Parameters for updating an existing release
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateReleaseParams {
    /// Release body/notes
    pub body: Option<String>,
    /// Whether this is a draft release
    pub draft: Option<bool>,
    /// Release name/title
    pub name: Option<String>,
    /// Whether this is a pre-release
    pub prerelease: Option<bool>,
}

/// The level of access a GitHub user has to a repository.
///
/// Returned by [`GitHubOperations::get_collaborator_permission`] and used
/// to gate PR comment commands: only collaborators with `Write`, `Maintain`,
/// or `Admin` access may issue version-override commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollaboratorPermission {
    /// Repository administrator — full access including destructive actions.
    Admin,
    /// Maintain access — can push, manage branches, and change some settings.
    Maintain,
    /// Write access — can push to branches and merge pull requests.
    Write,
    /// Triage access — can manage issues and PRs but cannot push.
    Triage,
    /// Read-only access.
    Read,
    /// No access (user is not a collaborator on the repository).
    None,
}

impl CollaboratorPermission {
    /// Returns `true` if this permission level is sufficient to issue
    /// PR comment version-override commands.
    ///
    /// Requires at least `Write` access (`Write`, `Maintain`, or `Admin`).
    #[must_use]
    pub fn can_issue_commands(&self) -> bool {
        matches!(
            self,
            CollaboratorPermission::Admin
                | CollaboratorPermission::Maintain
                | CollaboratorPermission::Write
        )
    }
}
