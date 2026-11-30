use super::*;
use crate::{
    traits::{
        event_source::{EventSourceKind, EventType, ProcessingEvent, RepositoryInfo},
        git_operations::{
            GetCommitsOptions, GitCommit, GitOperations, GitRepository, GitTag, ListTagsOptions,
        },
        github_operations::{
            CollaboratorPermission, CreatePullRequestParams, CreateReleaseParams, GitHubOperations,
            GitUser as GitHubUser, Label, PullRequest, PullRequestBranch, Release, Repository, Tag,
            UpdateReleaseParams,
        },
    },
    CoreError, CoreResult,
};
use async_trait::async_trait;
use chrono::Utc;
use std::sync::Arc;
use tokio::sync::Mutex;

// ─────────────────────────────────────────────────────────────────────────────
// Inline test double
// ─────────────────────────────────────────────────────────────────────────────

/// Configurable mock state for `TestGitHub`.
#[derive(Default)]
struct TestState {
    /// Tags returned by successful `create_tag`.
    created_tags: Vec<(String, String)>,
    /// Whether the next `create_tag` call should return `NotSupported` (tag exists).
    next_create_tag_conflict: bool,
    /// Whether `create_tag` always errors with a GitHub error.
    create_tag_github_error: bool,
    /// Whether `create_release` should return an error.
    create_release_error: bool,
    /// Whether `delete_branch` should return an error.
    delete_branch_error: bool,
    /// Releases stored (keyed by tag name) — returned by `get_release_by_tag`.
    releases_by_tag: std::collections::HashMap<String, Release>,
    /// Recorded `create_release` calls.
    created_releases: Vec<CreateReleaseParams>,
    /// Recorded `delete_branch` calls.
    deleted_branches: Vec<String>,
    /// Sequential release ID counter.
    next_release_id: u64,
    /// Bot login returned by `get_app_bot_login` (`None` = `release-regent[bot]`).
    bot_login: Option<String>,
    /// Whether `get_app_bot_login` should fail.
    bot_login_error: bool,
    /// Number of `get_app_bot_login` calls.
    bot_login_calls: u32,
}

#[derive(Clone)]
struct TestGitHub {
    state: Arc<Mutex<TestState>>,
}

impl TestGitHub {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(TestState {
                next_release_id: 1,
                ..Default::default()
            })),
        }
    }

    /// Make the next `create_tag` fail with `NotSupported` (tag already exists).
    async fn with_tag_conflict(self) -> Self {
        self.state.lock().await.next_create_tag_conflict = true;
        self
    }

    /// Make `create_tag` always fail with a generic `GitHub` error.
    async fn with_create_tag_github_error(self) -> Self {
        self.state.lock().await.create_tag_github_error = true;
        self
    }

    /// Customise the bot login returned by `get_app_bot_login`.
    async fn with_bot_login(self, login: &str) -> Self {
        self.state.lock().await.bot_login = Some(login.to_string());
        self
    }

    /// Make `get_app_bot_login` fail.
    async fn with_bot_login_error(self) -> Self {
        self.state.lock().await.bot_login_error = true;
        self
    }

    async fn bot_login_calls(&self) -> u32 {
        self.state.lock().await.bot_login_calls
    }

    /// Make `create_release` fail.
    async fn with_create_release_error(self) -> Self {
        self.state.lock().await.create_release_error = true;
        self
    }

    /// Make `delete_branch` fail (should be non-fatal).
    async fn with_delete_branch_error(self) -> Self {
        self.state.lock().await.delete_branch_error = true;
        self
    }

    /// Pre-load a release returned by `get_release_by_tag` for `tag_name`.
    async fn with_release_for_tag(self, tag_name: impl Into<String>, release: Release) -> Self {
        self.state
            .lock()
            .await
            .releases_by_tag
            .insert(tag_name.into(), release);
        self
    }

    async fn created_tags(&self) -> Vec<(String, String)> {
        self.state.lock().await.created_tags.clone()
    }

    async fn created_releases(&self) -> Vec<CreateReleaseParams> {
        self.state.lock().await.created_releases.clone()
    }

    async fn deleted_branches(&self) -> Vec<String> {
        self.state.lock().await.deleted_branches.clone()
    }
}

// ── GitOperations stub ────────────────────────────────────────────────────

#[async_trait]
impl GitOperations for TestGitHub {
    async fn get_commits_between(
        &self,
        _owner: &str,
        _repo: &str,
        _base: &str,
        _head: &str,
        _options: GetCommitsOptions,
    ) -> CoreResult<Vec<GitCommit>> {
        Ok(vec![])
    }

    async fn get_commit(&self, _owner: &str, _repo: &str, _sha: &str) -> CoreResult<GitCommit> {
        Err(CoreError::not_found("stub"))
    }

    async fn list_tags(
        &self,
        _owner: &str,
        _repo: &str,
        _options: ListTagsOptions,
    ) -> CoreResult<Vec<GitTag>> {
        Ok(vec![])
    }

    async fn get_tag(&self, _owner: &str, _repo: &str, _tag_name: &str) -> CoreResult<GitTag> {
        Err(CoreError::not_found("stub"))
    }

    async fn tag_exists(&self, _owner: &str, _repo: &str, _tag_name: &str) -> CoreResult<bool> {
        Ok(false)
    }

    async fn get_head_commit(
        &self,
        _owner: &str,
        _repo: &str,
        _branch: Option<&str>,
    ) -> CoreResult<GitCommit> {
        Err(CoreError::not_found("stub"))
    }

    async fn get_repository_info(&self, _owner: &str, _repo: &str) -> CoreResult<GitRepository> {
        Err(CoreError::not_found("stub"))
    }
}

// ── GitHubOperations impl ─────────────────────────────────────────────────

#[async_trait]
impl GitHubOperations for TestGitHub {
    async fn add_labels(
        &self,
        _owner: &str,
        _repo: &str,
        _issue_number: u64,
        _labels: &[&str],
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn create_branch(
        &self,
        _owner: &str,
        _repo: &str,
        _branch_name: &str,
        _sha: &str,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn create_issue_comment(
        &self,
        _owner: &str,
        _repo: &str,
        _issue_number: u64,
        _body: &str,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn create_pull_request(
        &self,
        owner: &str,
        repo: &str,
        params: CreatePullRequestParams,
    ) -> CoreResult<PullRequest> {
        let now = Utc::now();
        let r = stub_repo(owner, repo);
        Ok(PullRequest {
            number: 1,
            title: params.title,
            body: params.body,
            state: "open".to_string(),
            draft: false,
            created_at: now,
            updated_at: now,
            merged_at: None,
            user: stub_git_user(),
            head: PullRequestBranch {
                ref_name: params.head,
                sha: "abc".to_string(),
                repo: r.clone(),
            },
            base: PullRequestBranch {
                ref_name: params.base,
                sha: "def".to_string(),
                repo: r,
            },
        })
    }

    async fn create_release(
        &self,
        _owner: &str,
        _repo: &str,
        params: CreateReleaseParams,
    ) -> CoreResult<Release> {
        let mut st = self.state.lock().await;
        if st.create_release_error {
            return Err(CoreError::network("simulated release creation failure"));
        }
        let id = st.next_release_id;
        st.next_release_id += 1;
        st.created_releases.push(params.clone());
        let now = Utc::now();
        Ok(Release {
            id,
            tag_name: params.tag_name.clone(),
            name: params.name,
            body: params.body,
            draft: params.draft,
            prerelease: params.prerelease,
            created_at: now,
            published_at: Some(now),
            author: stub_git_user(),
            target_commitish: params
                .target_commitish
                .unwrap_or_else(|| params.tag_name.clone()),
        })
    }

    async fn create_tag(
        &self,
        _owner: &str,
        _repo: &str,
        tag_name: &str,
        commit_sha: &str,
        _message: Option<String>,
        _tagger: Option<GitHubUser>,
    ) -> CoreResult<Tag> {
        let mut st = self.state.lock().await;
        if st.create_tag_github_error {
            return Err(CoreError::network("simulated tag creation failure"));
        }
        if st.next_create_tag_conflict {
            st.next_create_tag_conflict = false;
            return Err(CoreError::not_supported(
                "create_tag",
                format!("tag '{tag_name}' already exists"),
            ));
        }
        st.created_tags
            .push((tag_name.to_string(), commit_sha.to_string()));
        let now = Utc::now();
        Ok(Tag {
            name: tag_name.to_string(),
            commit_sha: commit_sha.to_string(),
            message: None,
            tagger: None,
            created_at: Some(now),
        })
    }

    async fn delete_branch(&self, _owner: &str, _repo: &str, branch_name: &str) -> CoreResult<()> {
        let mut st = self.state.lock().await;
        if st.delete_branch_error {
            return Err(CoreError::network("simulated branch deletion failure"));
        }
        st.deleted_branches.push(branch_name.to_string());
        Ok(())
    }

    async fn force_update_branch(
        &self,
        _owner: &str,
        _repo: &str,
        _branch_name: &str,
        _sha: &str,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn get_collaborator_permission(
        &self,
        _owner: &str,
        _repo: &str,
        _username: &str,
    ) -> CoreResult<CollaboratorPermission> {
        Ok(CollaboratorPermission::Write)
    }

    async fn get_latest_release(&self, _owner: &str, _repo: &str) -> CoreResult<Option<Release>> {
        Ok(None)
    }

    async fn get_pull_request(
        &self,
        _owner: &str,
        _repo: &str,
        _pr_number: u64,
    ) -> CoreResult<PullRequest> {
        Err(CoreError::not_found("stub"))
    }

    async fn get_release_by_tag(
        &self,
        _owner: &str,
        _repo: &str,
        tag: &str,
    ) -> CoreResult<Release> {
        let st = self.state.lock().await;
        st.releases_by_tag
            .get(tag)
            .cloned()
            .ok_or_else(|| CoreError::not_found(format!("release for tag '{tag}'")))
    }

    async fn list_pr_labels(
        &self,
        _owner: &str,
        _repo: &str,
        _issue_number: u64,
    ) -> CoreResult<Vec<Label>> {
        Ok(vec![])
    }

    async fn list_pull_requests_for_commit(
        &self,
        _owner: &str,
        _repo: &str,
        _commit_sha: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        Ok(vec![])
    }

    async fn list_pull_requests(
        &self,
        _owner: &str,
        _repo: &str,
        _state: Option<&str>,
        _head: Option<&str>,
        _base: Option<&str>,
        _per_page: Option<u8>,
        _page: Option<u32>,
    ) -> CoreResult<Vec<PullRequest>> {
        Ok(vec![])
    }

    async fn list_releases(
        &self,
        _owner: &str,
        _repo: &str,
        _per_page: Option<u8>,
        _page: Option<u32>,
    ) -> CoreResult<Vec<Release>> {
        Ok(vec![])
    }

    async fn remove_label(
        &self,
        _owner: &str,
        _repo: &str,
        _issue_number: u64,
        _label_name: &str,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn search_pull_requests(
        &self,
        _owner: &str,
        _repo: &str,
        _query: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        Ok(vec![])
    }

    async fn update_pull_request(
        &self,
        _owner: &str,
        _repo: &str,
        pr_number: u64,
        title: Option<String>,
        body: Option<String>,
        state: Option<String>,
    ) -> CoreResult<PullRequest> {
        let now = Utc::now();
        let r = stub_repo("test", "repo");
        Ok(PullRequest {
            number: pr_number,
            title: title.unwrap_or_else(|| "updated".to_string()),
            body,
            state: state.unwrap_or_else(|| "open".to_string()),
            draft: false,
            created_at: now,
            updated_at: now,
            merged_at: None,
            user: stub_git_user(),
            head: PullRequestBranch {
                ref_name: "release/v1.0.0".to_string(),
                sha: "abc".to_string(),
                repo: r.clone(),
            },
            base: PullRequestBranch {
                ref_name: "main".to_string(),
                sha: "def".to_string(),
                repo: r,
            },
        })
    }

    async fn update_release(
        &self,
        _owner: &str,
        _repo: &str,
        _release_id: u64,
        _params: UpdateReleaseParams,
    ) -> CoreResult<Release> {
        Err(CoreError::not_supported("update_release", "stub"))
    }

    async fn create_issue(
        &self,
        _owner: &str,
        _repo: &str,
        _params: crate::traits::github_operations::CreateIssueParams,
    ) -> CoreResult<crate::traits::github_operations::Issue> {
        Err(CoreError::not_supported("create_issue", "stub"))
    }

    async fn list_issues(
        &self,
        _owner: &str,
        _repo: &str,
        _options: crate::traits::github_operations::ListIssuesOptions,
    ) -> CoreResult<Vec<crate::traits::github_operations::Issue>> {
        Ok(vec![])
    }

    async fn get_app_bot_login(&self) -> CoreResult<String> {
        let mut st = self.state.lock().await;
        st.bot_login_calls += 1;
        if st.bot_login_error {
            return Err(CoreError::network("bot login lookup failed"));
        }
        Ok(st
            .bot_login
            .clone()
            .unwrap_or_else(|| "release-regent[bot]".to_string()))
    }

    async fn get_installation_id_for_repo(&self, _owner: &str, _repo: &str) -> CoreResult<u64> {
        Ok(0)
    }

    async fn upsert_file(
        &self,
        _owner: &str,
        _repo: &str,
        _path: &str,
        _commit_message: &str,
        _content: &str,
        _branch: &str,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn get_file_content(
        &self,
        _owner: &str,
        _repo: &str,
        _path: &str,
        _branch: &str,
    ) -> CoreResult<Option<String>> {
        Ok(None)
    }

    async fn batch_commit_files(
        &self,
        _owner: &str,
        _repo: &str,
        _branch: &str,
        _files: &[crate::traits::github_operations::FileUpdate],
        _message: &str,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn batch_commit_files_rebased(
        &self,
        _owner: &str,
        _repo: &str,
        _branch: &str,
        _files: &[crate::traits::github_operations::FileUpdate],
        _message: &str,
        _parent_sha: &str,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn list_issue_comments(
        &self,
        _owner: &str,
        _repo: &str,
        _issue_number: u64,
    ) -> CoreResult<Vec<crate::traits::github_operations::IssueComment>> {
        Ok(vec![])
    }

    async fn update_issue_comment(
        &self,
        _owner: &str,
        _repo: &str,
        _comment_id: u64,
        _body: &str,
    ) -> CoreResult<()> {
        Ok(())
    }

    fn scoped_to(&self, _installation_id: u64) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Test helpers
// ─────────────────────────────────────────────────────────────────────────────

fn stub_repo(owner: &str, repo: &str) -> Repository {
    Repository {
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
    }
}

fn stub_git_user() -> GitHubUser {
    GitHubUser {
        name: "test-user".to_string(),
        email: "test@example.com".to_string(),
        login: Some("test-user".to_string()),
    }
}

fn stub_release(id: u64, tag_name: &str, prerelease: bool) -> Release {
    let now = Utc::now();
    Release {
        id,
        tag_name: tag_name.to_string(),
        name: Some(tag_name.to_string()),
        body: Some(String::new()),
        draft: false,
        prerelease,
        created_at: now,
        published_at: Some(now),
        author: stub_git_user(),
        target_commitish: tag_name.to_string(),
    }
}

/// Build a minimal [`ProcessingEvent`] representing a merged release PR.
///
/// `branch` is the head branch of the merged PR (e.g. `"release/v1.2.3"`).
/// `merge_sha` is the merge commit SHA.
/// `body` is the PR body content (may include `## Changelog` section).
fn make_release_pr_event(branch: &str, merge_sha: &str, body: &str) -> ProcessingEvent {
    let payload = serde_json::json!({
        "pull_request": {
            "number": 42,
            "head": {
                "ref": branch,
                "sha": merge_sha,
                "repo": { "full_name": "testorg/testrepo" }
            },
            "user": { "login": "release-regent[bot]" },
            "base": { "ref": "main", "repo": { "full_name": "testorg/testrepo" } },
            "merge_commit_sha": merge_sha,
            "body": body
        }
    });
    ProcessingEvent {
        event_id: "evt-001".to_string(),
        correlation_id: "corr-001".to_string(),
        event_type: EventType::ReleasePrMerged,
        repository: RepositoryInfo {
            owner: "testorg".to_string(),
            name: "testrepo".to_string(),
            default_branch: "main".to_string(),
        },
        payload,
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// extract_version_from_branch tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_extract_version_from_branch_valid_stable() {
    let v = extract_version_from_branch("release/v1.2.3", "release", "v").unwrap();
    assert_eq!(v.major, 1);
    assert_eq!(v.minor, 2);
    assert_eq!(v.patch, 3);
    assert!(v.prerelease.is_none());
}

#[test]
fn test_extract_version_from_branch_prerelease() {
    let v = extract_version_from_branch("release/v1.0.0-rc.1", "release", "v").unwrap();
    assert_eq!(v.major, 1);
    assert_eq!(v.minor, 0);
    assert_eq!(v.patch, 0);
    assert_eq!(v.prerelease.as_deref(), Some("rc.1"));
    assert!(v.is_prerelease());
}

#[test]
fn test_extract_version_from_branch_wrong_prefix_returns_error() {
    let err = extract_version_from_branch("feature/my-feature", "release", "v").unwrap_err();
    assert!(matches!(err, CoreError::InvalidInput { .. }));
}

#[test]
fn test_extract_version_from_branch_missing_v_prefix_returns_error() {
    // When version_prefix is "v", branch "release/1.2.3" (no v) should fail.
    let err = extract_version_from_branch("release/1.2.3", "release", "v").unwrap_err();
    assert!(matches!(err, CoreError::InvalidInput { .. }));
}

#[test]
fn test_extract_version_from_branch_invalid_semver_returns_error() {
    let err = extract_version_from_branch("release/vnot-semver", "release", "v").unwrap_err();
    assert!(matches!(
        err,
        CoreError::InvalidInput { .. } | CoreError::Versioning { .. }
    ));
}

#[test]
fn test_extract_version_from_branch_empty_version_prefix() {
    // With an empty version_prefix, branch "release/1.2.3" is valid.
    let v = extract_version_from_branch("release/1.2.3", "release", "").unwrap();
    assert_eq!(v.major, 1);
    assert_eq!(v.minor, 2);
    assert_eq!(v.patch, 3);
}

#[test]
fn test_extract_version_from_branch_empty_version_prefix_accepts_v_prefixed() {
    // With an empty version_prefix the pattern is "release/"; "release/v1.2.3" strips
    // the prefix to leave "v1.2.3" which is a valid semver (v-prefix is accepted by the parser).
    let v = extract_version_from_branch("release/v1.2.3", "release", "").unwrap();
    assert_eq!(v.major, 1);
    assert_eq!(v.minor, 2);
    assert_eq!(v.patch, 3);
}

/// Build a [`ProcessingEvent`] representing a merged release PR, including an
/// explicit `title` field in the payload.
///
/// Used to test the PR-title fallback in [`extract_version_from_pr`].
fn make_release_pr_event_with_title(
    branch: &str,
    title: &str,
    merge_sha: &str,
    body: &str,
) -> ProcessingEvent {
    let payload = serde_json::json!({
        "pull_request": {
            "number": 42,
            "title": title,
            "head": {
                "ref": branch,
                "sha": merge_sha,
                "repo": { "full_name": "testorg/testrepo" }
            },
            "user": { "login": "release-regent[bot]" },
            "base": { "ref": "main", "repo": { "full_name": "testorg/testrepo" } },
            "merge_commit_sha": merge_sha,
            "body": body
        }
    });
    ProcessingEvent {
        event_id: "evt-001".to_string(),
        correlation_id: "corr-001".to_string(),
        event_type: EventType::ReleasePrMerged,
        repository: RepositoryInfo {
            owner: "testorg".to_string(),
            name: "testrepo".to_string(),
            default_branch: "main".to_string(),
        },
        payload,
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// extract_version_from_pr tests  (BA-13)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_extract_version_from_pr_branch_path_takes_priority() {
    // Step 1 succeeds: title and body also contain versions but branch wins.
    let v = extract_version_from_pr(
        "release/v2.0.0",
        "chore(release): v9.9.9",
        "Release v8.8.8 notes",
        "release",
        "v",
    )
    .unwrap();
    assert_eq!(v.major, 2);
    assert_eq!(v.minor, 0);
    assert_eq!(v.patch, 0);
}

#[test]
fn test_extract_version_from_pr_title_fallback_conventional_commit() {
    // Step 1 fails (feature branch), step 2 extracts from conventional commit title.
    let v = extract_version_from_pr(
        "feature/my-feature",
        "chore(release): v1.5.0",
        "",
        "release",
        "v",
    )
    .unwrap();
    assert_eq!(v.major, 1);
    assert_eq!(v.minor, 5);
    assert_eq!(v.patch, 0);
}

#[test]
fn test_extract_version_from_pr_title_fallback_prerelease_token() {
    // Step 1 fails, step 2 extracts a pre-release version token from title.
    let v = extract_version_from_pr(
        "feature/my-feature",
        "chore(release): v3.0.0-rc.2",
        "",
        "release",
        "v",
    )
    .unwrap();
    assert_eq!(v.major, 3);
    assert_eq!(v.minor, 0);
    assert_eq!(v.patch, 0);
    assert_eq!(v.prerelease.as_deref(), Some("rc.2"));
}

#[test]
fn test_extract_version_from_pr_body_fallback_version_in_body() {
    // Steps 1 and 2 fail; step 3 extracts from body.
    let v = extract_version_from_pr(
        "feature/my-feature",
        "some title without version info",
        "This release contains changes for v3.1.4.",
        "release",
        "v",
    )
    .unwrap();
    assert_eq!(v.major, 3);
    assert_eq!(v.minor, 1);
    assert_eq!(v.patch, 4);
}

#[test]
fn test_extract_version_from_pr_body_fallback_no_v_prefix() {
    // Body fallback accepts version tokens without a `v` prefix.
    let v = extract_version_from_pr(
        "feature/x",
        "no version here",
        "Version 4.2.1 released",
        "release",
        "v",
    )
    .unwrap();
    assert_eq!(v.major, 4);
    assert_eq!(v.minor, 2);
    assert_eq!(v.patch, 1);
}

#[test]
fn test_extract_version_from_pr_all_sources_fail_returns_invalid_input() {
    let err = extract_version_from_pr("feature/x", "no version", "no version here", "release", "v")
        .unwrap_err();
    assert!(
        matches!(err, CoreError::InvalidInput { .. }),
        "Expected InvalidInput when all three fallbacks fail, got: {err:?}"
    );
}

#[test]
fn test_extract_version_from_pr_malformed_v_token_in_title_falls_through_to_body() {
    // Title has a `v`-prefixed token that is not valid semver; falls through to body.
    let v = extract_version_from_pr(
        "feature/not-a-release",
        "chore: vnot-semver update",
        "Body contains v1.2.3 as the actual version",
        "release",
        "v",
    )
    .unwrap();
    assert_eq!(v.major, 1);
    assert_eq!(v.minor, 2);
    assert_eq!(v.patch, 3);
}

#[test]
fn test_extract_version_from_pr_title_requires_v_prefix() {
    // Title has a bare version (no `v`) — title step must not match it; body
    // step may match it when reached.
    let v = extract_version_from_pr(
        "feature/x",
        "bump to 5.0.0",
        "releasing 5.0.0 today",
        "release",
        "v",
    )
    .unwrap();
    // Either body scan (step 3, no v-prefix required) found "5.0.0".
    assert_eq!(v.major, 5);
    assert_eq!(v.minor, 0);
    assert_eq!(v.patch, 0);
}

#[test]
fn test_extract_version_from_pr_branch_prerelease_version() {
    // Branch with a pre-release version — step 1 must succeed.
    let v = extract_version_from_pr(
        "release/v1.0.0-rc.1",
        "no version",
        "no version",
        "release",
        "v",
    )
    .unwrap();
    assert!(v.is_prerelease());
    assert_eq!(v.major, 1);
    assert_eq!(v.minor, 0);
    assert_eq!(v.patch, 0);
}

// Note: make_release_pr_event_with_title is defined above (before the
// extract_version_from_pr tests). Its integration tests appear later in the
// file alongside the other ReleaseAutomator::automate tests.

// ─────────────────────────────────────────────────────────────────────────────
// is_release_pr_branch tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_is_release_pr_branch_matching() {
    assert!(is_release_pr_branch("release/v1.2.3", "release", "v"));
    assert!(is_release_pr_branch(
        "release/v0.1.0-alpha.1",
        "release",
        "v"
    ));
}

#[test]
fn test_is_release_pr_branch_non_matching() {
    assert!(!is_release_pr_branch("feature/my-feature", "release", "v"));
    assert!(!is_release_pr_branch("fix/bug", "release", "v"));
    assert!(!is_release_pr_branch("release/no-version", "release", "v"));
    assert!(!is_release_pr_branch("main", "release", "v"));
}

#[test]
fn test_is_release_pr_branch_empty_version_prefix() {
    // With empty version_prefix the pattern is "release/"; both "release/1.2.3" and
    // "release/v1.2.3" start with that prefix and contain a valid semver suffix.
    assert!(is_release_pr_branch("release/1.2.3", "release", ""));
    assert!(is_release_pr_branch("release/v1.2.3", "release", ""));
}

// ─────────────────────────────────────────────────────────────────────────────
// ReleaseAutomator::automate tests
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_automate_happy_path_creates_tag_release_and_deletes_branch() {
    let github = TestGitHub::new();
    let config = AutomatorConfig::default();
    let automator = ReleaseAutomator::new(config, &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- feat: add widget [abc123def456789012345678901234567890abcd]\n",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert_eq!(release.tag_name, "v1.2.3");
    assert!(!release.prerelease);

    let tags = github.created_tags().await;
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].0, "v1.2.3");
    assert_eq!(tags[0].1, "deadbeef1234567890deadbeef1234567890abcd");

    let releases = github.created_releases().await;
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].tag_name, "v1.2.3");
    assert!(!releases[0].prerelease);
    assert!(
        !releases[0].draft,
        "AutomatorConfig::default() must default draft to false"
    );

    let branches = github.deleted_branches().await;
    assert_eq!(branches, vec!["release/v1.2.3"]);
}

#[tokio::test]
async fn test_automate_prerelease_version_sets_prerelease_flag() {
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event(
        "release/v1.0.0-rc.1",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- fix: prep rc [abc123def456789012345678901234567890abcd]\n",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert!(release.prerelease, "Expected prerelease flag to be set");
    assert_eq!(release.tag_name, "v1.0.0-rc.1");

    let releases = github.created_releases().await;
    assert_eq!(releases.len(), 1);
    assert!(releases[0].prerelease);
}

#[tokio::test]
async fn test_automate_stable_version_does_not_set_prerelease_flag() {
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event(
        "release/v2.0.0",
        "deadbeef1234567890deadbeef1234567890abcd",
        "",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert!(
        !release.prerelease,
        "Stable version must not set prerelease"
    );
}

#[tokio::test]
async fn test_automate_idempotent_tag_and_release_both_exist() {
    let existing_release = stub_release(42, "v1.2.3", false);
    let github = TestGitHub::new()
        .with_tag_conflict()
        .await
        .with_release_for_tag("v1.2.3", existing_release.clone())
        .await;
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert_eq!(
        release.id, 42,
        "Expected the pre-existing release to be returned"
    );

    // No new releases created, but branch deletion is still attempted so that
    // a previous run that succeeded at tag+release but failed at deletion can
    // be cleaned up on the next retry.
    assert!(
        github.created_releases().await.is_empty(),
        "No new release should be created when both tag and release exist"
    );
    assert_eq!(
        github.deleted_branches().await,
        vec!["release/v1.2.3".to_string()],
        "Branch should still be deleted in the idempotent path"
    );
}

#[tokio::test]
async fn test_automate_tag_exists_but_release_missing_resumes() {
    // Tag exists but release does not — automator should create the release.
    let github = TestGitHub::new().with_tag_conflict().await;
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- feat: resumed [abc123def456789012345678901234567890abcd]\n",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert_eq!(release.tag_name, "v1.2.3");

    let releases = github.created_releases().await;
    assert_eq!(
        releases.len(),
        1,
        "Release should be created from the existing tag"
    );

    // Branch should still be cleaned up.
    let branches = github.deleted_branches().await;
    assert_eq!(branches, vec!["release/v1.2.3"]);
}

#[tokio::test]
async fn test_automate_github_api_failure_on_tag_creation_propagates() {
    let github = TestGitHub::new().with_create_tag_github_error().await;
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "",
    );

    let err = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap_err();

    assert!(
        matches!(err, CoreError::Network { .. }),
        "Expected Network error from create_tag failure, got: {err:?}"
    );
}

#[tokio::test]
async fn test_automate_github_api_failure_on_release_creation_propagates() {
    let github = TestGitHub::new().with_create_release_error().await;
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "",
    );

    let err = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap_err();

    assert!(
        matches!(err, CoreError::Network { .. }),
        "Expected Network error from create_release failure, got: {err:?}"
    );
}

#[tokio::test]
async fn test_automate_branch_delete_failure_is_nonfatal() {
    let github = TestGitHub::new().with_delete_branch_error().await;
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "",
    );

    // Should succeed even though delete_branch fails.
    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert_eq!(release.tag_name, "v1.2.3");

    // Release was still created despite branch deletion failure.
    assert_eq!(github.created_releases().await.len(), 1);
}

#[tokio::test]
async fn test_automate_missing_head_ref_returns_invalid_input() {
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    // Payload without pull_request.head.ref
    let event = ProcessingEvent {
        event_id: "evt-bad".to_string(),
        correlation_id: "corr-bad".to_string(),
        event_type: EventType::ReleasePrMerged,
        repository: RepositoryInfo {
            owner: "org".to_string(),
            name: "repo".to_string(),
            default_branch: "main".to_string(),
        },
        payload: serde_json::json!({ "pull_request": { "number": 1 } }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let err = automator
        .automate("org", "repo", &event, "corr-bad")
        .await
        .unwrap_err();
    assert!(
        matches!(err, CoreError::InvalidInput { .. }),
        "Expected InvalidInput for missing head.ref, got: {err:?}"
    );
}

#[tokio::test]
async fn test_automate_missing_merge_sha_returns_invalid_input() {
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    // Payload has head.ref but no merge_commit_sha or head.sha
    let event = ProcessingEvent {
        event_id: "evt-bad".to_string(),
        correlation_id: "corr-bad".to_string(),
        event_type: EventType::ReleasePrMerged,
        repository: RepositoryInfo {
            owner: "org".to_string(),
            name: "repo".to_string(),
            default_branch: "main".to_string(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.0.0" }
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let err = automator
        .automate("org", "repo", &event, "corr-bad")
        .await
        .unwrap_err();
    assert!(
        matches!(err, CoreError::InvalidInput { .. }),
        "Expected InvalidInput for missing both SHAs, got: {err:?}"
    );
}

#[tokio::test]
async fn test_automate_invalid_branch_version_returns_error() {
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    // Branch starts with release/v but has invalid semver
    let event = make_release_pr_event(
        "release/vnot-valid",
        "deadbeef1234567890deadbeef1234567890abcd",
        "",
    );

    let err = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap_err();
    // With the fallback chain in place, all three sources (branch, title, body)
    // are tried before returning. The catch-all in extract_version_from_pr always
    // returns CoreError::InvalidInput, so CoreError::Versioning is no longer
    // reachable here.
    assert!(
        matches!(err, CoreError::InvalidInput { .. }),
        "Expected InvalidInput when all fallbacks fail, got: {err:?}"
    );
}

#[tokio::test]
async fn test_automate_changelog_extracted_from_pr_body() {
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let body = "## Changelog\n\n- feat: add widget [abc123def456789012345678901234567890abcd]\n- fix: bug [bcd234ef0123456789012345678901234567890ef]\n\n## Notes\n\nSee wiki.";
    let event = make_release_pr_event(
        "release/v1.0.0",
        "deadbeef1234567890deadbeef1234567890abcd",
        body,
    );

    automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let releases = github.created_releases().await;
    assert_eq!(releases.len(), 1);
    let release_body = releases[0].body.as_deref().unwrap_or("");
    assert!(
        release_body.contains("add widget"),
        "Release body should contain changelog entry"
    );
    assert!(
        !release_body.contains("See wiki"),
        "Release body should not contain content after changelog section"
    );
}

#[tokio::test]
async fn test_automate_fallback_sha_used_when_merge_commit_sha_absent() {
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    // Payload uses head.sha as fallback (no merge_commit_sha field).
    let event = ProcessingEvent {
        event_id: "evt-001".to_string(),
        correlation_id: "corr-001".to_string(),
        event_type: EventType::ReleasePrMerged,
        repository: RepositoryInfo {
            owner: "testorg".to_string(),
            name: "testrepo".to_string(),
            default_branch: "main".to_string(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": {
                    "ref": "release/v1.5.0",
                    "sha": "cafebabe1234567890cafebabe1234567890abcd",
                    "repo": { "full_name": "testorg/testrepo" }
                },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "testorg/testrepo" } },
                "body": ""
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let tags = github.created_tags().await;
    assert_eq!(tags.len(), 1);
    assert_eq!(
        tags[0].1, "cafebabe1234567890cafebabe1234567890abcd",
        "Should use head.sha when merge_commit_sha is absent"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// ReleaseAutomator::automate — BA-13 fallback chain integration tests
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_automate_title_fallback_when_branch_version_is_invalid() {
    // Branch name has an invalid semver suffix but the PR title contains a
    // valid `v`-prefixed version token.
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event_with_title(
        "release/vnot-valid",
        "chore(release): v1.5.0",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n- fix: something",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert_eq!(release.tag_name, "v1.5.0");

    let tags = github.created_tags().await;
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].0, "v1.5.0");
}

#[tokio::test]
async fn test_automate_body_fallback_when_branch_and_title_lack_version() {
    // Neither the branch name nor the PR title yields a valid version; the
    // automator must fall back to the PR body.
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event_with_title(
        "feature/my-feature",
        "chore: some useful update",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\nThis release ships v2.3.4 of the system.",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert_eq!(release.tag_name, "v2.3.4");

    let tags = github.created_tags().await;
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].0, "v2.3.4");
}

#[tokio::test]
async fn test_automate_all_fallbacks_fail_returns_invalid_input() {
    // All three sources fail to yield a valid semver — automate must return
    // CoreError::InvalidInput so the event loop can treat it as a permanent
    // failure (not retried).
    let github = TestGitHub::new();
    let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

    let event = make_release_pr_event_with_title(
        "feature/my-feature",
        "chore: no version here",
        "deadbeef1234567890deadbeef1234567890abcd",
        "",
    );

    let err = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap_err();

    assert!(
        matches!(err, CoreError::InvalidInput { .. }),
        "Expected InvalidInput when all fallbacks fail, got: {err:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// version_prefix regression tests
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_automate_empty_version_prefix_creates_tag_without_v() {
    // Regression: when version_prefix = "", the created tag must be "1.2.3" not "v1.2.3".
    let github = TestGitHub::new();
    let config = AutomatorConfig {
        version_prefix: String::new(),
        ..AutomatorConfig::default()
    };
    let automator = ReleaseAutomator::new(config, &github);

    let event = make_release_pr_event(
        "release/1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- feat: add widget [abc123def456789012345678901234567890abcd]\n",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert_eq!(release.tag_name, "1.2.3", "tag must have no v prefix");

    let tags = github.created_tags().await;
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].0, "1.2.3", "created tag name must have no v prefix");
}

#[tokio::test]
async fn test_automate_custom_version_prefix_creates_tag_with_prefix() {
    // When version_prefix = "release-", the created tag must be "release-1.2.3".
    let github = TestGitHub::new();
    let config = AutomatorConfig {
        version_prefix: "release-".to_string(),
        ..AutomatorConfig::default()
    };
    let automator = ReleaseAutomator::new(config, &github);

    let event = make_release_pr_event_with_title(
        "feature/not-a-release-branch",
        "chore(release): v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- feat: something\n",
    );

    let result = automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let AutomatorResult::Created { release } = result;
    assert_eq!(
        release.tag_name, "release-1.2.3",
        "tag must use the configured prefix"
    );

    let tags = github.created_tags().await;
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].0, "release-1.2.3");
}

// ─────────────────────────────────────────────────────────────────────────────
// generate_release_notes config tests
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_automate_generate_release_notes_true_sets_flag_in_api_call() {
    // When AutomatorConfig::generate_release_notes is true, the API request
    // must pass generate_release_notes: true so GitHub generates release notes.
    let github = TestGitHub::new();
    let config = AutomatorConfig {
        generate_release_notes: true,
        ..AutomatorConfig::default()
    };
    let automator = ReleaseAutomator::new(config, &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- feat: add widget [abc123def456789012345678901234567890abcd]\n",
    );

    automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let releases = github.created_releases().await;
    assert_eq!(releases.len(), 1);
    assert!(
        releases[0].generate_release_notes,
        "generate_release_notes must be true when configured as true"
    );
}

#[tokio::test]
async fn test_automate_generate_release_notes_false_clears_flag_in_api_call() {
    // When AutomatorConfig::generate_release_notes is false (the default),
    // the API request must pass generate_release_notes: false.
    let github = TestGitHub::new();
    let config = AutomatorConfig {
        generate_release_notes: false,
        ..AutomatorConfig::default()
    };
    let automator = ReleaseAutomator::new(config, &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- feat: add widget [abc123def456789012345678901234567890abcd]\n",
    );

    automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let releases = github.created_releases().await;
    assert_eq!(releases.len(), 1);
    assert!(
        !releases[0].generate_release_notes,
        "generate_release_notes must be false when configured as false"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// draft config tests (GitHub issue #140)
//
// `release-regent.toml`'s `[releases] draft = true` must be honoured by
// `ReleaseAutomator::automate`: the `CreateReleaseParams.draft` flag passed to
// `GitHubOperations::create_release` must mirror `AutomatorConfig::draft`
// rather than being hardcoded.
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_automate_draft_true_sets_draft_flag_in_api_call() {
    // When AutomatorConfig::draft is true, the API request must pass
    // draft: true so GitHub creates the release as a draft.
    let github = TestGitHub::new();
    let config = AutomatorConfig {
        draft: true,
        ..AutomatorConfig::default()
    };
    let automator = ReleaseAutomator::new(config, &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- feat: add widget [abc123def456789012345678901234567890abcd]\n",
    );

    automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let releases = github.created_releases().await;
    assert_eq!(releases.len(), 1);
    assert!(
        releases[0].draft,
        "draft must be true when AutomatorConfig::draft is configured as true"
    );
}

#[tokio::test]
async fn test_automate_draft_false_clears_draft_flag_in_api_call() {
    // When AutomatorConfig::draft is false (the default), the API request
    // must pass draft: false so GitHub publishes the release immediately.
    let github = TestGitHub::new();
    let config = AutomatorConfig {
        draft: false,
        ..AutomatorConfig::default()
    };
    let automator = ReleaseAutomator::new(config, &github);

    let event = make_release_pr_event(
        "release/v1.2.3",
        "deadbeef1234567890deadbeef1234567890abcd",
        "## Changelog\n\n- feat: add widget [abc123def456789012345678901234567890abcd]\n",
    );

    automator
        .automate("testorg", "testrepo", &event, "corr-001")
        .await
        .unwrap();

    let releases = github.created_releases().await;
    assert_eq!(releases.len(), 1);
    assert!(
        !releases[0].draft,
        "draft must be false when AutomatorConfig::draft is configured as false"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Property-based tests
//
// These tests verify that `extract_version_from_branch` and
// `extract_version_from_pr` behave correctly for arbitrary inputs: they never
// panic, successful parses always yield valid round-trippable semver, and the
// branch-wins invariant holds when the branch is a valid release branch.
// ─────────────────────────────────────────────────────────────────────────────

mod property_tests {
    use super::*;
    use crate::versioning::VersionCalculator;
    use proptest::prelude::*;

    proptest! {
        /// A branch of the form `release/v{M}.{N}.{P}` always parses successfully
        /// and yields exactly the embedded major, minor, and patch components.
        #[test]
        fn prop_extract_version_from_branch_valid_triple_always_succeeds(
            major in 0u64..=9_999u64,
            minor in 0u64..=9_999u64,
            patch in 0u64..=9_999u64,
        ) {
            let branch = format!("release/v{major}.{minor}.{patch}");
            let result = extract_version_from_branch(&branch, "release", "v");
            prop_assert!(result.is_ok(), "valid branch should parse Ok; got {result:?}");
            let v = result.unwrap();
            prop_assert_eq!(v.major, major);
            prop_assert_eq!(v.minor, minor);
            prop_assert_eq!(v.patch, patch);
            prop_assert!(v.prerelease.is_none());
        }

        /// When extraction succeeds for an arbitrary branch string, the resulting
        /// version must be non-empty and must survive a round-trip through
        /// `VersionCalculator::parse_version`.
        #[test]
        fn prop_extract_version_from_branch_ok_is_round_trippable(
            branch in "[a-zA-Z0-9./_-]{0,50}",
        ) {
            let result = extract_version_from_branch(&branch, "release", "v");
            if let Ok(v) = result {
                let s = v.to_string();
                prop_assert!(!s.is_empty());
                let reparsed = VersionCalculator::parse_version(&s);
                prop_assert!(reparsed.is_ok(), "re-parse of '{s}' failed");
                prop_assert_eq!(reparsed.unwrap(), v);
            }
        }

        /// A branch whose prefix does not match `release/v` must always yield
        /// an error, regardless of what valid semver version appears in the suffix.
        #[test]
        fn prop_extract_version_from_branch_wrong_prefix_always_errors(
            major in 0u64..=999u64,
            minor in 0u64..=999u64,
            patch in 0u64..=999u64,
        ) {
            let branch = format!("feature/v{major}.{minor}.{patch}");
            let result = extract_version_from_branch(&branch, "release", "v");
            prop_assert!(result.is_err(), "wrong prefix must yield Err");
        }

        /// When the PR head branch is a valid release branch, `extract_version_from_pr`
        /// always returns `Ok` with the version from the branch, regardless of the PR
        /// title and body (branch name takes priority in the fallback chain).
        #[test]
        fn prop_extract_version_from_pr_valid_branch_overrides_title_and_body(
            major in 0u64..=999u64,
            minor in 0u64..=999u64,
            patch in 0u64..=999u64,
            title in "[a-zA-Z0-9: ().-]{0,60}",
            body  in "[a-zA-Z0-9: ().-]{0,100}",
        ) {
            let branch = format!("release/v{major}.{minor}.{patch}");
            let result = extract_version_from_pr(&branch, &title, &body, "release", "v");
            prop_assert!(result.is_ok(), "valid branch must yield Ok");
            let v = result.unwrap();
            prop_assert_eq!(v.major, major);
            prop_assert_eq!(v.minor, minor);
            prop_assert_eq!(v.patch, patch);
        }

        /// `extract_version_from_pr` never panics for arbitrary inputs; when it
        /// returns `Ok`, the version must be non-empty and round-trippable through
        /// `VersionCalculator::parse_version`.
        #[test]
        fn prop_extract_version_from_pr_ok_result_is_always_valid_semver(
            branch in "[a-zA-Z0-9./_-]{0,50}",
            title  in "[a-zA-Z0-9: ()v.-]{0,80}",
            body   in "[a-zA-Z0-9: ()v.\n-]{0,200}",
        ) {
            let result = extract_version_from_pr(&branch, &title, &body, "release", "v");
            if let Ok(v) = result {
                let s = v.to_string();
                prop_assert!(!s.is_empty());
                let reparsed = VersionCalculator::parse_version(&s);
                prop_assert!(reparsed.is_ok());
                prop_assert_eq!(reparsed.unwrap(), v);
            }
        }

        /// The custom `version_prefix` parameter is respected: a branch of the form
        /// `release/{prefix}{M}.{N}.{P}` succeeds, while the same branch with the
        /// default `"v"` prefix fails when the configured prefix is different.
        #[test]
        fn prop_extract_version_from_branch_custom_prefix_accepted(
            major in 0u64..=99u64,
            minor in 0u64..=99u64,
            patch in 0u64..=99u64,
        ) {
            // With an empty version prefix the branch has no "v" before the version.
            let branch = format!("release/{major}.{minor}.{patch}");
            let result_empty = extract_version_from_branch(&branch, "release", "");
            prop_assert!(result_empty.is_ok(), "empty prefix branch should parse Ok");
            let v = result_empty.unwrap();
            prop_assert_eq!(v.major, major);
            prop_assert_eq!(v.minor, minor);
            prop_assert_eq!(v.patch, patch);

            // The same branch must fail with the default "v" prefix.
            let result_v = extract_version_from_branch(&branch, "release", "v");
            prop_assert!(result_v.is_err(), "branch without v should fail with v prefix");
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Head-repository (fork) rejection (#222)
// ─────────────────────────────────────────────────────────────────────────────

mod head_repo_rejection {
    use crate::release_automator::{
        payload_release_pr_head_repo_rejection, release_pr_head_repo_rejection, HeadRepoRejection,
    };
    use serde_json::json;

    fn payload(head: serde_json::Value, base: serde_json::Value) -> serde_json::Value {
        json!({ "pull_request": {
            "head": { "ref": "release/v9.0.0", "repo": head },
            "user": { "login": "release-regent[bot]" },
            "base": { "ref": "main", "repo": base },
        }})
    }

    #[test]
    fn payload_same_repo_is_accepted() {
        let p = payload(
            json!({ "full_name": "acme/app" }),
            json!({ "full_name": "acme/app" }),
        );
        assert_eq!(payload_release_pr_head_repo_rejection(&p), Ok(()));
    }

    #[test]
    fn payload_same_repo_is_accepted_even_when_base_repo_is_itself_a_fork() {
        let p = payload(
            json!({ "full_name": "acme/app", "fork": true }),
            json!({ "full_name": "acme/app", "fork": true }),
        );
        assert_eq!(payload_release_pr_head_repo_rejection(&p), Ok(()));
    }

    #[test]
    fn payload_fork_is_rejected_with_both_names() {
        let p = payload(
            json!({ "full_name": "evil/app", "fork": true }),
            json!({ "full_name": "acme/app" }),
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&p),
            Err(HeadRepoRejection::ForeignHeadRepository {
                head: "evil/app".into(),
                base: "acme/app".into()
            })
        );
    }

    #[test]
    fn payload_null_or_missing_or_empty_repo_is_rejected() {
        for p in [
            payload(json!(null), json!({ "full_name": "acme/app" })),
            payload(json!({ "full_name": "acme/app" }), json!(null)),
            payload(json!({ "full_name": "" }), json!({ "full_name": "" })),
            json!({}),
        ] {
            assert_eq!(
                payload_release_pr_head_repo_rejection(&p),
                Err(HeadRepoRejection::MissingRepositoryInfo)
            );
        }
    }

    #[test]
    fn rejection_display_names_both_repositories() {
        let msg = HeadRepoRejection::ForeignHeadRepository {
            head: "evil/app".into(),
            base: "acme/app".into(),
        }
        .to_string();
        assert!(msg.contains("evil/app") && msg.contains("acme/app"));
    }

    fn pr_with(head_full: &str, base_full: &str) -> crate::traits::github_operations::PullRequest {
        use crate::traits::github_operations::{PullRequest, PullRequestBranch, Repository};
        let repo = |full: &str| Repository {
            clone_url: String::new(),
            default_branch: "main".into(),
            description: None,
            full_name: full.into(),
            homepage: None,
            id: 1,
            name: "app".into(),
            owner: "acme".into(),
            private: false,
            ssh_url: String::new(),
        };
        let now = chrono::Utc::now();
        PullRequest {
            base: PullRequestBranch {
                ref_name: "main".into(),
                repo: repo(base_full),
                sha: "b".into(),
            },
            body: None,
            created_at: now,
            draft: false,
            head: PullRequestBranch {
                ref_name: "release/v9.0.0".into(),
                repo: repo(head_full),
                sha: "h".into(),
            },
            merged_at: None,
            number: 1,
            state: "open".into(),
            title: "t".into(),
            updated_at: now,
            user: crate::traits::github_operations::GitUser {
                name: "u".into(),
                email: "u@x".into(),
                login: Some("u".into()),
            },
        }
    }

    #[test]
    fn pr_struct_same_repo_accepted_fork_rejected() {
        assert_eq!(
            release_pr_head_repo_rejection(&pr_with("acme/app", "ACME/app")),
            Ok(())
        );
        assert!(matches!(
            release_pr_head_repo_rejection(&pr_with("evil/app", "acme/app")),
            Err(HeadRepoRejection::ForeignHeadRepository { .. })
        ));
        assert_eq!(
            release_pr_head_repo_rejection(&pr_with("", "acme/app")),
            Err(HeadRepoRejection::MissingRepositoryInfo)
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Repository identity (id) comparison (#222)
// ─────────────────────────────────────────────────────────────────────────────

mod head_repo_identity {
    use crate::release_automator::{
        payload_release_pr_head_repo_rejection, release_pr_head_repo_rejection,
    };
    use serde_json::json;

    fn payload_with_ids(
        head_name: &str,
        head_id: serde_json::Value,
        base_name: &str,
        base_id: serde_json::Value,
    ) -> serde_json::Value {
        json!({ "pull_request": {
            "head": { "ref": "release/v9.0.0", "repo": { "full_name": head_name, "id": head_id } },
            "user": { "login": "release-regent[bot]" },
            "base": { "ref": "main", "repo": { "full_name": base_name, "id": base_id } },
        }})
    }

    #[test]
    fn payload_same_name_but_different_ids_is_rejected() {
        // A deleted-and-recreated or renamed fork can reuse the base name.
        let p = payload_with_ids("acme/app", json!(111), "acme/app", json!(222));
        assert!(payload_release_pr_head_repo_rejection(&p).is_err());
    }

    #[test]
    fn payload_different_ids_rejected_regardless_of_order() {
        let p = payload_with_ids("acme/app", json!(222), "acme/app", json!(111));
        assert!(payload_release_pr_head_repo_rejection(&p).is_err());
    }

    #[test]
    fn payload_equal_nonzero_ids_and_names_is_accepted() {
        let p = payload_with_ids("acme/app", json!(111), "acme/app", json!(111));
        assert_eq!(payload_release_pr_head_repo_rejection(&p), Ok(()));
    }

    #[test]
    fn payload_head_id_zero_is_rejected() {
        let p = payload_with_ids("acme/app", json!(0), "acme/app", json!(111));
        assert!(payload_release_pr_head_repo_rejection(&p).is_err());
    }

    #[test]
    fn payload_base_id_zero_is_rejected() {
        let p = payload_with_ids("acme/app", json!(111), "acme/app", json!(0));
        assert!(payload_release_pr_head_repo_rejection(&p).is_err());
    }

    #[test]
    fn payload_both_ids_zero_is_rejected_even_though_equal() {
        let p = payload_with_ids("acme/app", json!(0), "acme/app", json!(0));
        assert!(payload_release_pr_head_repo_rejection(&p).is_err());
    }

    #[test]
    fn payload_equal_ids_do_not_override_a_name_mismatch() {
        let p = payload_with_ids("evil/app", json!(111), "acme/app", json!(111));
        assert!(payload_release_pr_head_repo_rejection(&p).is_err());
    }

    #[test]
    fn payload_without_ids_falls_back_to_name_comparison() {
        let ok = json!({ "pull_request": {
            "head": { "repo": { "full_name": "acme/app" } },
            "user": { "login": "release-regent[bot]" },
            "base": { "repo": { "full_name": "acme/app" } },
        }});
        let bad = json!({ "pull_request": {
            "head": { "repo": { "full_name": "evil/app" } },
            "user": { "login": "release-regent[bot]" },
            "base": { "repo": { "full_name": "acme/app" } },
        }});
        assert_eq!(payload_release_pr_head_repo_rejection(&ok), Ok(()));
        assert!(payload_release_pr_head_repo_rejection(&bad).is_err());
    }

    fn pr_with_ids(
        head_id: u64,
        base_id: u64,
        head_name: &str,
        base_name: &str,
    ) -> crate::traits::github_operations::PullRequest {
        use crate::traits::github_operations::{
            GitUser, PullRequest, PullRequestBranch, Repository,
        };
        let repo = |id: u64, full: &str| Repository {
            clone_url: String::new(),
            default_branch: "main".into(),
            description: None,
            full_name: full.into(),
            homepage: None,
            id,
            name: "app".into(),
            owner: "acme".into(),
            private: false,
            ssh_url: String::new(),
        };
        let now = chrono::Utc::now();
        PullRequest {
            base: PullRequestBranch {
                ref_name: "main".into(),
                repo: repo(base_id, base_name),
                sha: "b".into(),
            },
            body: None,
            created_at: now,
            draft: false,
            head: PullRequestBranch {
                ref_name: "release/v9.0.0".into(),
                repo: repo(head_id, head_name),
                sha: "h".into(),
            },
            merged_at: None,
            number: 1,
            state: "open".into(),
            title: "t".into(),
            updated_at: now,
            user: GitUser {
                name: "u".into(),
                email: "u@x".into(),
                login: Some("u".into()),
            },
        }
    }

    #[test]
    fn pr_struct_same_name_but_different_ids_is_rejected() {
        assert!(
            release_pr_head_repo_rejection(&pr_with_ids(111, 222, "acme/app", "acme/app")).is_err()
        );
    }

    #[test]
    fn pr_struct_equal_nonzero_ids_and_names_is_accepted() {
        assert_eq!(
            release_pr_head_repo_rejection(&pr_with_ids(111, 111, "acme/app", "acme/app")),
            Ok(())
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Head-repository check: adversarial payload edge cases (#222)
// ─────────────────────────────────────────────────────────────────────────────

mod head_repo_adversarial {
    use crate::release_automator::{
        payload_release_pr_head_repo_rejection, release_pr_head_repo_rejection, HeadRepoRejection,
    };
    use serde_json::{json, Value};

    fn repo_obj(name: &Value, id: Option<Value>) -> Value {
        match id {
            Some(id) => json!({ "full_name": name, "id": id }),
            None => json!({ "full_name": name }),
        }
    }

    fn payload(head: Value, base: Value) -> Value {
        json!({ "pull_request": {
            "head": { "ref": "release/v9.0.0", "repo": head },
            "user": { "login": "release-regent[bot]" },
            "base": { "ref": "main", "repo": base },
        }})
    }

    fn foreign(head: &str, base: &str) -> Result<(), HeadRepoRejection> {
        Err(HeadRepoRejection::ForeignHeadRepository {
            head: head.into(),
            base: base.into(),
        })
    }

    #[test]
    fn payload_id_mismatch_reports_foreign_with_both_names() {
        let p = payload(
            repo_obj(&json!("acme/app"), Some(json!(1))),
            repo_obj(&json!("acme/app"), Some(json!(2))),
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&p),
            foreign("acme/app", "acme/app")
        );
    }

    #[test]
    fn payload_zero_id_reports_missing_info_not_foreign() {
        let p = payload(
            repo_obj(&json!("acme/app"), Some(json!(0))),
            repo_obj(&json!("acme/app"), Some(json!(5))),
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&p),
            Err(HeadRepoRejection::MissingRepositoryInfo)
        );
    }

    #[test]
    fn payload_one_sided_id_falls_back_to_names() {
        let same_head_only = payload(
            repo_obj(&json!("acme/app"), Some(json!(7))),
            repo_obj(&json!("acme/app"), None),
        );
        let same_base_only = payload(
            repo_obj(&json!("acme/app"), None),
            repo_obj(&json!("acme/app"), Some(json!(7))),
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&same_head_only),
            Ok(())
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&same_base_only),
            Ok(())
        );

        let diff_head_only = payload(
            repo_obj(&json!("evil/app"), Some(json!(7))),
            repo_obj(&json!("acme/app"), None),
        );
        let diff_base_only = payload(
            repo_obj(&json!("evil/app"), None),
            repo_obj(&json!("acme/app"), Some(json!(7))),
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&diff_head_only),
            foreign("evil/app", "acme/app")
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&diff_base_only),
            foreign("evil/app", "acme/app")
        );
    }

    #[test]
    fn payload_one_sided_zero_id_is_rejected_as_malformed() {
        let p = payload(
            repo_obj(&json!("acme/app"), Some(json!(0))),
            repo_obj(&json!("acme/app"), None),
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&p),
            Err(HeadRepoRejection::MissingRepositoryInfo)
        );
    }

    #[test]
    fn payload_huge_ids_are_compared_exactly() {
        let eq = payload(
            repo_obj(&json!("acme/app"), Some(json!(u64::MAX))),
            repo_obj(&json!("acme/app"), Some(json!(u64::MAX))),
        );
        let ne = payload(
            repo_obj(&json!("acme/app"), Some(json!(u64::MAX))),
            repo_obj(&json!("acme/app"), Some(json!(u64::MAX - 1))),
        );
        assert_eq!(payload_release_pr_head_repo_rejection(&eq), Ok(()));
        assert_eq!(
            payload_release_pr_head_repo_rejection(&ne),
            foreign("acme/app", "acme/app")
        );
    }

    #[test]
    fn payload_present_but_non_u64_id_is_rejected_as_malformed() {
        // String / float / negative / null / bool / array / overflowing ids are
        // present but not usable as u64 ids: reject as malformed on either
        // side, regardless of whether the names match.
        let odd_ids = [
            json!("111"),
            json!(111.5),
            json!(-1),
            json!(null),
            json!(true),
            json!([111]),
            json!({}),
            json!(1.8446744073709552e19),
        ];
        for id in odd_ids {
            for (head_name, base_name) in [("acme/app", "acme/app"), ("evil/app", "acme/app")] {
                let bad_head = payload(
                    repo_obj(&json!(head_name), Some(id.clone())),
                    repo_obj(&json!(base_name), Some(json!(111))),
                );
                let bad_base = payload(
                    repo_obj(&json!(head_name), Some(json!(111))),
                    repo_obj(&json!(base_name), Some(id.clone())),
                );
                let bad_head_no_base_id = payload(
                    repo_obj(&json!(head_name), Some(id.clone())),
                    repo_obj(&json!(base_name), None),
                );
                for p in [bad_head, bad_base, bad_head_no_base_id] {
                    assert_eq!(
                        payload_release_pr_head_repo_rejection(&p),
                        Err(HeadRepoRejection::MissingRepositoryInfo),
                        "id {id} must be rejected as malformed: {p}"
                    );
                }
            }
        }
    }

    #[test]
    fn payload_name_comparison_is_ascii_case_insensitive_only() {
        let ok = payload(
            repo_obj(&json!("ACME/App"), None),
            repo_obj(&json!("acme/app"), None),
        );
        assert_eq!(payload_release_pr_head_repo_rejection(&ok), Ok(()));

        // Kelvin sign U+212A folds to ASCII k under Unicode case folding but
        // must not be treated as equal to it.
        let kelvin = payload(
            repo_obj(&json!("acme/\u{212A}it"), None),
            repo_obj(&json!("acme/kit"), None),
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&kelvin),
            foreign("acme/\u{212A}it", "acme/kit")
        );
    }

    #[test]
    fn payload_whitespace_and_path_variants_are_not_equal() {
        for head in ["acme/app ", " acme/app", "acme/app/", "acme//app", "acme"] {
            let p = payload(
                repo_obj(&json!(head), None),
                repo_obj(&json!("acme/app"), None),
            );
            assert_eq!(
                payload_release_pr_head_repo_rejection(&p),
                foreign(head, "acme/app"),
                "head `{head}`"
            );
        }
    }

    #[test]
    fn payload_empty_or_non_string_names_are_missing_info() {
        let cases = [
            payload(
                repo_obj(&json!(""), None),
                repo_obj(&json!("acme/app"), None),
            ),
            payload(
                repo_obj(&json!("acme/app"), None),
                repo_obj(&json!(""), None),
            ),
            payload(
                repo_obj(&json!(42), None),
                repo_obj(&json!("acme/app"), None),
            ),
            payload(
                repo_obj(&json!("acme/app"), None),
                repo_obj(&json!(null), None),
            ),
            payload(json!({}), json!({ "full_name": "acme/app" })),
            payload(json!("acme/app"), json!("acme/app")),
            json!({ "pull_request": null }),
            json!({ "pull_request": { "head": null, "base": null } }),
        ];
        for p in cases {
            assert_eq!(
                payload_release_pr_head_repo_rejection(&p),
                Err(HeadRepoRejection::MissingRepositoryInfo),
                "payload {p}"
            );
        }
    }

    #[test]
    fn payload_both_names_empty_is_rejected_not_treated_as_equal() {
        let p = payload(
            repo_obj(&json!(""), Some(json!(1))),
            repo_obj(&json!(""), Some(json!(1))),
        );
        assert_eq!(
            payload_release_pr_head_repo_rejection(&p),
            Err(HeadRepoRejection::MissingRepositoryInfo)
        );
    }

    fn pr(head: (&str, u64), base: (&str, u64)) -> crate::traits::github_operations::PullRequest {
        use crate::traits::github_operations::{
            GitUser, PullRequest, PullRequestBranch, Repository,
        };
        let repo = |(full, id): (&str, u64)| Repository {
            clone_url: String::new(),
            default_branch: "main".into(),
            description: None,
            full_name: full.into(),
            homepage: None,
            id,
            name: "app".into(),
            owner: "acme".into(),
            private: false,
            ssh_url: String::new(),
        };
        let now = chrono::Utc::now();
        PullRequest {
            base: PullRequestBranch {
                ref_name: "main".into(),
                repo: repo(base),
                sha: "b".into(),
            },
            body: None,
            created_at: now,
            draft: false,
            head: PullRequestBranch {
                ref_name: "release/v9.0.0".into(),
                repo: repo(head),
                sha: "h".into(),
            },
            merged_at: None,
            number: 1,
            state: "open".into(),
            title: "t".into(),
            updated_at: now,
            user: GitUser {
                name: "u".into(),
                email: "u@x".into(),
                login: Some("u".into()),
            },
        }
    }

    #[test]
    fn pr_struct_zero_id_means_unknown_and_falls_back_to_names() {
        // Zero on either or both sides is "unknown" on the struct path.
        for (h, b) in [(0, 5), (5, 0), (0, 0)] {
            assert_eq!(
                release_pr_head_repo_rejection(&pr(("acme/app", h), ("acme/app", b))),
                Ok(()),
                "ids ({h},{b})"
            );
            assert_eq!(
                release_pr_head_repo_rejection(&pr(("evil/app", h), ("acme/app", b))),
                foreign("evil/app", "acme/app"),
                "ids ({h},{b})"
            );
        }
    }

    #[test]
    fn pr_struct_id_mismatch_with_case_different_names_is_rejected() {
        assert_eq!(
            release_pr_head_repo_rejection(&pr(("ACME/app", 1), ("acme/app", 2))),
            foreign("ACME/app", "acme/app")
        );
    }

    #[test]
    fn pr_struct_empty_names_are_missing_info_regardless_of_ids() {
        assert_eq!(
            release_pr_head_repo_rejection(&pr(("", 1), ("", 1))),
            Err(HeadRepoRejection::MissingRepositoryInfo)
        );
        assert_eq!(
            release_pr_head_repo_rejection(&pr(("acme/app", 1), ("", 1))),
            Err(HeadRepoRejection::MissingRepositoryInfo)
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// ReleaseAutomator::automate defence in depth: fork payloads (#222)
//
// Convention chosen: `automate` returns `Err(CoreError::InvalidInput)` (the
// same variant it already uses for malformed payloads) BEFORE any GitHub call.
// ─────────────────────────────────────────────────────────────────────────────

mod automate_fork_rejection {
    use super::*;

    fn event_with_repos(head: serde_json::Value, base: serde_json::Value) -> ProcessingEvent {
        let mut event = make_release_pr_event(
            "release/v1.2.3",
            "deadbeef1234567890deadbeef1234567890abcd",
            "## Changelog\n\n- feat: add widget\n",
        );
        event.payload["pull_request"]["head"]["repo"] = head;
        event.payload["pull_request"]["base"]["repo"] = base;
        event
    }

    fn fork_event() -> ProcessingEvent {
        event_with_repos(
            serde_json::json!({ "full_name": "evil/testrepo", "fork": true }),
            serde_json::json!({ "full_name": "testorg/testrepo" }),
        )
    }

    #[tokio::test]
    async fn fork_payload_is_rejected_with_invalid_input() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

        let err = automator
            .automate("testorg", "testrepo", &fork_event(), "corr-001")
            .await
            .unwrap_err();

        assert!(matches!(err, CoreError::InvalidInput { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn fork_payload_creates_no_tag() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

        let _ = automator
            .automate("testorg", "testrepo", &fork_event(), "corr-001")
            .await;

        assert!(github.created_tags().await.is_empty());
    }

    #[tokio::test]
    async fn fork_payload_creates_no_release() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

        let _ = automator
            .automate("testorg", "testrepo", &fork_event(), "corr-001")
            .await;

        assert!(github.created_releases().await.is_empty());
    }

    #[tokio::test]
    async fn fork_payload_deletes_no_branch() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

        let _ = automator
            .automate("testorg", "testrepo", &fork_event(), "corr-001")
            .await;

        assert!(github.deleted_branches().await.is_empty());
    }

    #[tokio::test]
    async fn payload_with_null_head_repo_is_rejected_without_side_effects() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_with_repos(
            serde_json::Value::Null,
            serde_json::json!({ "full_name": "testorg/testrepo" }),
        );

        let result = automator
            .automate("testorg", "testrepo", &event, "corr-001")
            .await;

        assert!(result.is_err());
        assert!(github.created_tags().await.is_empty());
        assert!(github.created_releases().await.is_empty());
        assert!(github.deleted_branches().await.is_empty());
    }

    #[tokio::test]
    async fn same_name_but_different_repo_ids_is_rejected_without_side_effects() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_with_repos(
            serde_json::json!({ "full_name": "testorg/testrepo", "id": 111 }),
            serde_json::json!({ "full_name": "testorg/testrepo", "id": 222 }),
        );

        let result = automator
            .automate("testorg", "testrepo", &event, "corr-001")
            .await;

        assert!(result.is_err());
        assert!(github.created_tags().await.is_empty());
        assert!(github.created_releases().await.is_empty());
    }

    #[tokio::test]
    async fn same_repo_payload_still_creates_tag_release_and_deletes_branch() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_with_repos(
            serde_json::json!({ "full_name": "testorg/testrepo", "id": 111 }),
            serde_json::json!({ "full_name": "TestOrg/TestRepo", "id": 111 }),
        );

        automator
            .automate("testorg", "testrepo", &event, "corr-001")
            .await
            .expect("same-repo release PR must be automated");

        assert_eq!(github.created_tags().await.len(), 1);
        assert_eq!(github.created_releases().await.len(), 1);
        assert_eq!(
            github.deleted_branches().await,
            vec!["release/v1.2.3".to_string()]
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Author verification (#223): pure functions
// ─────────────────────────────────────────────────────────────────────────────

mod author_rejection {
    use crate::release_automator::{
        payload_release_pr_author_rejection, release_pr_author_rejection, AuthorRejection,
    };
    use crate::traits::github_operations::{GitUser, PullRequest, PullRequestBranch, Repository};
    use serde_json::json;

    const BOT: &str = "release-regent[bot]";

    fn repo() -> Repository {
        Repository {
            id: 1,
            name: "app".into(),
            full_name: "acme/app".into(),
            owner: "acme".into(),
            description: None,
            private: false,
            default_branch: "main".into(),
            clone_url: String::new(),
            ssh_url: String::new(),
            homepage: None,
        }
    }

    fn pr_by(login: Option<&str>) -> PullRequest {
        let now = chrono::Utc::now();
        let branch = |r: &str| PullRequestBranch {
            ref_name: r.into(),
            repo: repo(),
            sha: "abc".into(),
        };
        PullRequest {
            base: branch("main"),
            body: None,
            created_at: now,
            draft: false,
            head: branch("release/v1.0.0"),
            merged_at: None,
            number: 1,
            state: "open".into(),
            title: "t".into(),
            updated_at: now,
            user: GitUser {
                name: "n".into(),
                email: "e@example.com".into(),
                login: login.map(str::to_string),
            },
        }
    }

    fn payload_by(login: serde_json::Value) -> serde_json::Value {
        json!({ "pull_request": { "user": { "login": login } } })
    }

    fn foreign(actual: &str, expected: &str) -> Result<(), AuthorRejection> {
        Err(AuthorRejection::ForeignAuthor {
            actual: actual.into(),
            expected: expected.into(),
        })
    }

    // ── payload ──────────────────────────────────────────────────────────

    #[test]
    fn payload_bot_author_is_accepted() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!(BOT)), BOT),
            Ok(())
        );
    }

    #[test]
    fn payload_accepts_a_custom_slug_when_it_matches_expected() {
        assert_eq!(
            payload_release_pr_author_rejection(
                &payload_by(json!("my-regent[bot]")),
                "my-regent[bot]"
            ),
            Ok(())
        );
    }

    #[test]
    fn payload_default_bot_is_rejected_when_expected_is_a_custom_slug() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!(BOT)), "my-regent[bot]"),
            foreign(BOT, "my-regent[bot]")
        );
    }

    #[test]
    fn payload_comparison_is_ascii_case_insensitive() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!("Release-Regent[BOT]")), BOT),
            Ok(())
        );
    }

    #[test]
    fn payload_other_user_is_rejected_with_both_logins() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!("octocat")), BOT),
            foreign("octocat", BOT)
        );
    }

    #[test]
    fn payload_another_bot_is_rejected() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!("dependabot[bot]")), BOT),
            foreign("dependabot[bot]", BOT)
        );
    }

    #[test]
    fn payload_human_with_slug_name_but_no_bot_suffix_is_rejected() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!("release-regent")), BOT),
            foreign("release-regent", BOT)
        );
    }

    #[test]
    fn payload_login_that_prefixes_expected_is_rejected() {
        assert!(
            payload_release_pr_author_rejection(&payload_by(json!("release-regent[bot")), BOT)
                .is_err()
        );
        assert!(payload_release_pr_author_rejection(&payload_by(json!("release")), BOT).is_err());
    }

    #[test]
    fn payload_login_that_extends_expected_is_rejected() {
        for l in [
            "release-regent[bot]x",
            "xrelease-regent[bot]",
            "evil-release-regent[bot]",
            "release-regent[bot][bot]",
            "release-regent[bot]-fork",
        ] {
            assert!(
                payload_release_pr_author_rejection(&payload_by(json!(l)), BOT).is_err(),
                "{l} must be rejected"
            );
        }
    }

    #[test]
    fn payload_login_containing_expected_is_rejected() {
        assert!(payload_release_pr_author_rejection(
            &payload_by(json!("a-release-regent[bot]-b")),
            BOT
        )
        .is_err());
    }

    #[test]
    fn payload_whitespace_padded_login_is_rejected() {
        for l in [
            " release-regent[bot]",
            "release-regent[bot] ",
            "release-regent[bot]\n",
            "\trelease-regent[bot]",
            "release-regent [bot]",
            "release-regent[bot]\u{a0}",
        ] {
            assert!(
                payload_release_pr_author_rejection(&payload_by(json!(l)), BOT).is_err(),
                "{l:?} must be rejected"
            );
        }
    }

    #[test]
    fn payload_whitespace_padded_expected_does_not_match_clean_login() {
        assert!(payload_release_pr_author_rejection(
            &payload_by(json!(BOT)),
            " release-regent[bot]"
        )
        .is_err());
    }

    #[test]
    fn payload_unicode_lookalikes_are_rejected() {
        for l in [
            "release-regent[bot]\u{200b}",
            "r\u{435}lease-regent[bot]",
            "release\u{2010}regent[bot]",
            "release-regent\u{ff3b}bot\u{ff3d}",
        ] {
            assert!(
                payload_release_pr_author_rejection(&payload_by(json!(l)), BOT).is_err(),
                "{l:?} must be rejected"
            );
        }
    }

    #[test]
    fn payload_kelvin_sign_does_not_fold_to_ascii_k() {
        // Only ASCII case folding is allowed.
        assert!(payload_release_pr_author_rejection(&payload_by(json!("\u{212a}")), "k").is_err());
    }

    #[test]
    fn payload_missing_user_fails_closed() {
        assert_eq!(
            payload_release_pr_author_rejection(&json!({ "pull_request": {} }), BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
        assert_eq!(
            payload_release_pr_author_rejection(&json!({}), BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn payload_null_user_fails_closed() {
        assert_eq!(
            payload_release_pr_author_rejection(&json!({ "pull_request": { "user": null } }), BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn payload_user_without_login_fails_closed() {
        assert_eq!(
            payload_release_pr_author_rejection(&json!({ "pull_request": { "user": {} } }), BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn payload_null_login_fails_closed() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!(null)), BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn payload_non_string_login_fails_closed() {
        for v in [
            json!(42),
            json!(true),
            json!([BOT]),
            json!({ "login": BOT }),
            json!(1.5),
        ] {
            assert_eq!(
                payload_release_pr_author_rejection(&payload_by(v.clone()), BOT),
                Err(AuthorRejection::MissingAuthorInfo),
                "{v} must fail closed"
            );
        }
    }

    #[test]
    fn payload_empty_login_fails_closed() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!("")), BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn payload_empty_expected_never_matches_even_an_empty_login() {
        assert!(payload_release_pr_author_rejection(&payload_by(json!("")), "").is_err());
        assert!(payload_release_pr_author_rejection(&payload_by(json!(BOT)), "").is_err());
        assert!(payload_release_pr_author_rejection(&payload_by(json!(null)), "").is_err());
    }

    #[test]
    fn payload_empty_expected_with_real_login_is_missing_info() {
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!("octocat")), ""),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn payload_other_bot_fields_are_not_used_as_author() {
        let p = json!({
            "sender": { "login": BOT },
            "user": { "login": BOT },
            "pull_request": { "merged_by": { "login": BOT }, "head": { "user": { "login": BOT } } }
        });
        assert_eq!(
            payload_release_pr_author_rejection(&p, BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn payload_very_long_login_is_rejected_without_panic() {
        let long = "a".repeat(1_000_000);
        assert!(payload_release_pr_author_rejection(&payload_by(json!(long)), BOT).is_err());
    }

    #[test]
    fn payload_very_long_matching_login_is_accepted() {
        let long = format!("{}[bot]", "a".repeat(100_000));
        assert_eq!(
            payload_release_pr_author_rejection(&payload_by(json!(long.clone())), &long),
            Ok(())
        );
    }

    #[test]
    fn payload_very_long_login_differing_in_last_char_is_rejected() {
        let a = format!("{}x", "a".repeat(100_000));
        let b = format!("{}y", "a".repeat(100_000));
        assert!(payload_release_pr_author_rejection(&payload_by(json!(a)), &b).is_err());
    }

    // ── struct ───────────────────────────────────────────────────────────

    #[test]
    fn pr_bot_author_is_accepted() {
        assert_eq!(release_pr_author_rejection(&pr_by(Some(BOT)), BOT), Ok(()));
    }

    #[test]
    fn pr_comparison_is_ascii_case_insensitive() {
        assert_eq!(
            release_pr_author_rejection(&pr_by(Some("RELEASE-REGENT[bot]")), BOT),
            Ok(())
        );
    }

    #[test]
    fn pr_other_user_is_rejected_with_both_logins() {
        assert_eq!(
            release_pr_author_rejection(&pr_by(Some("octocat")), BOT),
            foreign("octocat", BOT)
        );
    }

    #[test]
    fn pr_human_with_slug_name_but_no_bot_suffix_is_rejected() {
        assert!(release_pr_author_rejection(&pr_by(Some("release-regent")), BOT).is_err());
    }

    #[test]
    fn pr_prefix_suffix_and_whitespace_variants_are_rejected() {
        for l in [
            "release-regent[bot",
            "release-regent[bot]x",
            " release-regent[bot]",
            "release-regent[bot] ",
        ] {
            assert!(
                release_pr_author_rejection(&pr_by(Some(l)), BOT).is_err(),
                "{l:?}"
            );
        }
    }

    #[test]
    fn pr_missing_login_fails_closed() {
        assert_eq!(
            release_pr_author_rejection(&pr_by(None), BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn pr_empty_login_fails_closed() {
        assert_eq!(
            release_pr_author_rejection(&pr_by(Some("")), BOT),
            Err(AuthorRejection::MissingAuthorInfo)
        );
    }

    #[test]
    fn pr_empty_expected_fails_closed() {
        assert!(release_pr_author_rejection(&pr_by(Some(BOT)), "").is_err());
        assert!(release_pr_author_rejection(&pr_by(Some("")), "").is_err());
        assert!(release_pr_author_rejection(&pr_by(None), "").is_err());
    }

    #[test]
    fn pr_name_field_is_not_used_as_the_login() {
        let mut pr = pr_by(Some("octocat"));
        pr.user.name = BOT.into();
        assert!(release_pr_author_rejection(&pr, BOT).is_err());
    }

    // ── Display ──────────────────────────────────────────────────────────

    #[test]
    fn display_foreign_author_names_both_logins() {
        let text = AuthorRejection::ForeignAuthor {
            actual: "octocat".into(),
            expected: BOT.into(),
        }
        .to_string();
        assert!(text.contains("octocat"), "{text}");
        assert!(text.contains(BOT), "{text}");
    }

    #[test]
    fn display_missing_info_is_short_and_distinct_from_foreign() {
        let missing = AuthorRejection::MissingAuthorInfo.to_string();
        let foreign = AuthorRejection::ForeignAuthor {
            actual: "a".into(),
            expected: "b".into(),
        }
        .to_string();
        assert!(!missing.is_empty());
        assert!(missing.len() < 120, "{missing}");
        assert_ne!(missing, foreign);
        assert!(!missing.contains('\n'));
    }

    #[test]
    fn display_does_not_leak_more_than_login_names() {
        let text = AuthorRejection::ForeignAuthor {
            actual: "octocat".into(),
            expected: BOT.into(),
        }
        .to_string();
        let stripped = text.replace("octocat", "").replace(BOT, "");
        assert!(!stripped.is_empty(), "display must carry explanatory text");
        assert!(stripped.len() < 120, "{text}");
    }

    // ── proptest ─────────────────────────────────────────────────────────

    mod props {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn identical_logins_always_accepted(login in "[A-Za-z0-9-]{1,30}\\[bot\\]") {
                prop_assert_eq!(
                    payload_release_pr_author_rejection(&payload_by(json!(login.clone())), &login),
                    Ok(())
                );
            }

            #[test]
            fn ascii_case_variants_always_accepted(login in "[A-Za-z0-9-]{1,30}\\[bot\\]") {
                prop_assert_eq!(
                    payload_release_pr_author_rejection(
                        &payload_by(json!(login.to_ascii_uppercase())),
                        &login.to_ascii_lowercase()
                    ),
                    Ok(())
                );
            }

            #[test]
            fn acceptance_is_exactly_non_empty_ascii_case_insensitive_equality(
                actual in ".{0,40}",
                expected in ".{0,40}"
            ) {
                let accepted = payload_release_pr_author_rejection(
                    &payload_by(json!(actual.clone())),
                    &expected,
                )
                .is_ok();
                let should_accept = !actual.is_empty()
                    && !expected.is_empty()
                    && actual.eq_ignore_ascii_case(&expected);
                prop_assert_eq!(accepted, should_accept);
            }

            #[test]
            fn padding_a_valid_login_is_always_rejected(
                prefix in "[ \t\n]{0,3}",
                suffix in "[ \t\n]{0,3}"
            ) {
                prop_assume!(!prefix.is_empty() || !suffix.is_empty());
                let login = format!("{prefix}{BOT}{suffix}");
                prop_assert!(
                    payload_release_pr_author_rejection(&payload_by(json!(login)), BOT).is_err()
                );
            }

            #[test]
            fn extending_a_valid_login_is_always_rejected(extra in "[a-z0-9-]{1,10}") {
                let after = format!("{BOT}{extra}");
                let before = format!("{extra}{BOT}");
                prop_assert!(
                    payload_release_pr_author_rejection(&payload_by(json!(after)), BOT).is_err()
                );
                prop_assert!(
                    payload_release_pr_author_rejection(&payload_by(json!(before)), BOT).is_err()
                );
            }

            #[test]
            fn payload_and_struct_checks_agree(actual in ".{0,30}", expected in ".{0,30}") {
                let p = payload_release_pr_author_rejection(
                    &payload_by(json!(actual.clone())),
                    &expected,
                );
                let s = release_pr_author_rejection(&pr_by(Some(&actual)), &expected);
                prop_assert_eq!(p, s);
            }

            #[test]
            fn arbitrary_login_values_never_panic(s in ".{0,200}", e in ".{0,200}") {
                let _ = payload_release_pr_author_rejection(&payload_by(json!(s.clone())), &e);
                let _ = release_pr_author_rejection(&pr_by(Some(&s)), &e);
            }

            #[test]
            fn non_string_login_types_fail_closed(
                value in prop_oneof![
                    Just(json!(null)),
                    any::<bool>().prop_map(|b| json!(b)),
                    any::<i64>().prop_map(|n| json!(n)),
                    any::<f64>().prop_map(|n| json!(n)),
                    proptest::collection::vec(any::<i64>(), 0..3).prop_map(|v| json!(v)),
                    Just(json!([BOT])),
                    Just(json!({ "login": BOT })),
                ],
                expected in ".{0,30}"
            ) {
                prop_assert_eq!(
                    payload_release_pr_author_rejection(&payload_by(value), &expected),
                    Err(AuthorRejection::MissingAuthorInfo)
                );
                prop_assert_eq!(
                    payload_release_pr_author_rejection(&payload_by(json!(BOT)), ""),
                    Err(AuthorRejection::MissingAuthorInfo)
                );
            }

            #[test]
            fn odd_payload_shapes_never_panic_and_fail_closed(
                shape in prop_oneof![
                    Just(json!(null)),
                    Just(json!([])),
                    Just(json!("release-regent[bot]")),
                    Just(json!({})),
                    Just(json!({ "pull_request": null })),
                    Just(json!({ "pull_request": [] })),
                    Just(json!({ "pull_request": { "user": null } })),
                    Just(json!({ "pull_request": { "user": "release-regent[bot]" } })),
                    Just(json!({ "pull_request": { "user": {} } })),
                    Just(json!({ "pull_request": { "user": [] } })),
                    Just(json!({ "pull_request": { "User": { "login": "release-regent[bot]" } } })),
                    Just(json!({ "pull_request": { "user": { "Login": "release-regent[bot]" } } })),
                    Just(json!({
                        "sender": { "login": "release-regent[bot]" },
                        "pull_request": { "merged_by": { "login": "release-regent[bot]" } }
                    })),
                ],
                expected in ".{0,30}"
            ) {
                prop_assert_eq!(
                    payload_release_pr_author_rejection(&shape, &expected),
                    Err(AuthorRejection::MissingAuthorInfo)
                );
                prop_assert_eq!(
                    payload_release_pr_author_rejection(&shape, BOT),
                    Err(AuthorRejection::MissingAuthorInfo)
                );
            }

            #[test]
            fn non_ascii_lookalikes_never_match_the_bot(
                // Substitute one ASCII character of the bot login with a Unicode
                // character that folds to / resembles it.
                idx in 0usize..BOT.len(),
                repl in prop_oneof![
                    Just('\u{212A}'), // KELVIN SIGN (lowercases to 'k')
                    Just('\u{017F}'), // LATIN SMALL LETTER LONG S
                    Just('\u{0131}'), // dotless i
                    Just('\u{0430}'), // Cyrillic a
                    Just('\u{0435}'), // Cyrillic e
                    Just('\u{FF4F}'), // fullwidth o
                    Just('\u{200B}'), // zero width space
                    Just('\u{FF3B}'), // fullwidth [
                ]
            ) {
                let mut chars: Vec<char> = BOT.chars().collect();
                chars[idx] = repl;
                let spoof: String = chars.into_iter().collect();
                prop_assume!(spoof != BOT);
                prop_assert!(
                    payload_release_pr_author_rejection(&payload_by(json!(spoof.clone())), BOT)
                        .is_err(),
                    "{spoof:?} must not match"
                );
                prop_assert!(release_pr_author_rejection(&pr_by(Some(&spoof)), BOT).is_err());
            }

            #[test]
            fn bot_suffix_variants_are_exact(
                slug in "[a-z][a-z0-9-]{0,20}",
                suffix in prop_oneof![
                    Just(""), Just("[bot]"), Just("[BOT]"), Just("[bot"), Just("bot]"),
                    Just("[bot]]"), Just("[[bot]"), Just(" [bot]"), Just("[ bot]"),
                    Just("(bot)"), Just("-bot"), Just("\u{FF3B}bot]"),
                ]
            ) {
                let actual = format!("{slug}{suffix}");
                let expected = format!("{slug}[bot]");
                let accepted = payload_release_pr_author_rejection(
                    &payload_by(json!(actual)), &expected
                ).is_ok();
                prop_assert_eq!(accepted, suffix.eq_ignore_ascii_case("[bot]"));
            }

            #[test]
            fn very_long_logins_never_panic_and_fail_closed(
                n in 1usize..200_000,
                ch in prop_oneof![Just('a'), Just('\u{1F600}'), Just('\u{0301}')]
            ) {
                let long: String = std::iter::repeat(ch).take(n).collect();
                prop_assert!(
                    payload_release_pr_author_rejection(&payload_by(json!(long.clone())), BOT)
                        .is_err()
                );
                // The same long string on both sides is a legitimate exact match.
                if ch == 'a' {
                    prop_assert!(
                        payload_release_pr_author_rejection(&payload_by(json!(long.clone())), &long)
                            .is_ok()
                    );
                }
                let _ = release_pr_author_rejection(&pr_by(Some(&long)), BOT);
            }

            #[test]
            fn arbitrary_bytes_lossy_logins_never_panic(
                bytes in proptest::collection::vec(any::<u8>(), 0..256),
                e in ".{0,20}"
            ) {
                let s = String::from_utf8_lossy(&bytes).into_owned();
                let _ = payload_release_pr_author_rejection(&payload_by(json!(s.clone())), &e);
                let _ = release_pr_author_rejection(&pr_by(Some(&s)), &e);
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// ReleaseAutomator::automate: author verification (#223)
// ─────────────────────────────────────────────────────────────────────────────

mod automate_author_rejection {
    use super::*;

    const SHA: &str = "deadbeef1234567890deadbeef1234567890abcd";

    fn event_by(login: serde_json::Value) -> ProcessingEvent {
        let mut event = make_release_pr_event("release/v1.2.3", SHA, "## Changelog\n\n- feat: x\n");
        event.payload["pull_request"]["user"] = serde_json::json!({ "login": login });
        event
    }

    fn event_without_user() -> ProcessingEvent {
        let mut event = make_release_pr_event("release/v1.2.3", SHA, "## Changelog\n\n- feat: x\n");
        event.payload["pull_request"]
            .as_object_mut()
            .unwrap()
            .remove("user");
        event
    }

    async fn assert_no_mutations(github: &TestGitHub) {
        assert!(github.created_tags().await.is_empty(), "tag created");
        assert!(
            github.created_releases().await.is_empty(),
            "release created"
        );
        assert!(github.deleted_branches().await.is_empty(), "branch deleted");
    }

    #[tokio::test]
    async fn bot_authored_release_pr_is_still_automated() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("release-regent[bot]"));

        automator
            .automate("testorg", "testrepo", &event, "c")
            .await
            .expect("bot authored PR must be automated");

        assert_eq!(github.created_tags().await.len(), 1);
        assert_eq!(github.created_releases().await.len(), 1);
        assert_eq!(
            github.deleted_branches().await,
            vec!["release/v1.2.3".to_string()]
        );
    }

    #[tokio::test]
    async fn bot_login_is_looked_up_from_the_app_not_hardcoded() {
        let github = TestGitHub::new().with_bot_login("my-regent[bot]").await;
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("my-regent[bot]"));

        automator
            .automate("testorg", "testrepo", &event, "c")
            .await
            .expect("PR authored by the customised app bot must be automated");

        assert_eq!(github.created_tags().await.len(), 1);
        assert_eq!(github.bot_login_calls().await, 1);
    }

    #[tokio::test]
    async fn default_bot_author_is_rejected_when_app_slug_is_customised() {
        let github = TestGitHub::new().with_bot_login("my-regent[bot]").await;
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("release-regent[bot]"));

        let result = automator.automate("testorg", "testrepo", &event, "c").await;

        assert!(
            matches!(result, Err(CoreError::InvalidInput { .. })),
            "{result:?}"
        );
        assert_no_mutations(&github).await;
    }

    #[tokio::test]
    async fn human_authored_release_pr_is_rejected_with_invalid_input() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("octocat"));

        let err = automator
            .automate("testorg", "testrepo", &event, "c")
            .await
            .unwrap_err();

        assert!(matches!(err, CoreError::InvalidInput { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn rejection_names_the_payload_field_and_the_constant_text() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("octocat"));

        let err = automator
            .automate("testorg", "testrepo", &event, "c")
            .await
            .unwrap_err();

        let text = err.to_string();
        assert!(text.contains("payload"), "{text}");
        assert!(text.contains(crate::AUTHOR_PAYLOAD_REJECTED), "{text}");
    }

    #[tokio::test]
    async fn rejection_message_does_not_leak_logins() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("attacker-login"));

        let err = automator
            .automate("testorg", "testrepo", &event, "c")
            .await
            .unwrap_err();

        let text = err.to_string();
        assert!(text.contains(crate::AUTHOR_PAYLOAD_REJECTED), "{text}");
        assert!(!text.contains("attacker-login"), "{text}");
        assert!(!text.contains("release-regent[bot]"), "{text}");
    }

    #[tokio::test]
    async fn foreign_author_creates_no_tag_release_or_branch_deletion() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("octocat"));

        let _ = automator.automate("testorg", "testrepo", &event, "c").await;

        assert_no_mutations(&github).await;
    }

    #[tokio::test]
    async fn slug_without_bot_suffix_is_rejected_without_mutations() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("release-regent"));

        let result = automator.automate("testorg", "testrepo", &event, "c").await;

        assert!(result.is_err());
        assert_no_mutations(&github).await;
    }

    #[tokio::test]
    async fn padded_bot_login_is_rejected_without_mutations() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("release-regent[bot] "));

        let result = automator.automate("testorg", "testrepo", &event, "c").await;

        assert!(result.is_err());
        assert_no_mutations(&github).await;
    }

    #[tokio::test]
    async fn missing_author_fails_closed_without_mutations() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);

        let result = automator
            .automate("testorg", "testrepo", &event_without_user(), "c")
            .await;

        assert!(
            matches!(result, Err(CoreError::InvalidInput { .. })),
            "{result:?}"
        );
        assert_no_mutations(&github).await;
    }

    #[tokio::test]
    async fn null_non_string_and_empty_author_fail_closed_without_mutations() {
        for v in [
            serde_json::json!(null),
            serde_json::json!(7),
            serde_json::json!(""),
        ] {
            let github = TestGitHub::new();
            let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
            let event = event_by(v.clone());

            let result = automator.automate("testorg", "testrepo", &event, "c").await;

            assert!(result.is_err(), "{v}");
            assert_no_mutations(&github).await;
        }
    }

    #[tokio::test]
    async fn bot_login_lookup_failure_fails_closed_without_mutations() {
        let github = TestGitHub::new().with_bot_login_error().await;
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("release-regent[bot]"));

        let result = automator.automate("testorg", "testrepo", &event, "c").await;

        assert!(result.is_err(), "lookup failure must not allow the release");
        assert_no_mutations(&github).await;
    }

    #[tokio::test]
    async fn bot_login_lookup_failure_returns_the_lookup_error_not_invalid_input() {
        let github = TestGitHub::new().with_bot_login_error().await;
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("release-regent[bot]"));

        let err = automator
            .automate("testorg", "testrepo", &event, "c")
            .await
            .unwrap_err();

        assert!(
            matches!(err, CoreError::Network { .. }),
            "lookup error must be propagated: {err:?}"
        );
        assert!(github.bot_login_calls().await >= 1);
    }

    #[tokio::test]
    async fn fork_with_wrong_author_is_rejected_without_mutations() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let mut event = event_by(serde_json::json!("octocat"));
        event.payload["pull_request"]["head"]["repo"] =
            serde_json::json!({ "full_name": "evil/testrepo", "fork": true });

        let result = automator.automate("testorg", "testrepo", &event, "c").await;

        assert!(matches!(result, Err(CoreError::InvalidInput { .. })));
        assert_no_mutations(&github).await;
    }

    #[tokio::test]
    async fn fork_with_bot_author_is_still_rejected_by_the_fork_check() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let mut event = event_by(serde_json::json!("release-regent[bot]"));
        event.payload["pull_request"]["head"]["repo"] =
            serde_json::json!({ "full_name": "evil/testrepo", "fork": true });

        let err = automator
            .automate("testorg", "testrepo", &event, "c")
            .await
            .unwrap_err();

        assert!(
            err.to_string().contains(crate::FORK_PAYLOAD_REJECTED),
            "{err}"
        );
        assert_no_mutations(&github).await;
    }

    #[tokio::test]
    async fn same_repo_with_wrong_author_reports_the_author_text_not_the_fork_text() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let event = event_by(serde_json::json!("octocat"));

        let err = automator
            .automate("testorg", "testrepo", &event, "c")
            .await
            .unwrap_err();

        let text = err.to_string();
        assert!(!text.contains(crate::FORK_PAYLOAD_REJECTED), "{text}");
        assert!(text.contains(crate::AUTHOR_PAYLOAD_REJECTED), "{text}");
    }

    #[tokio::test]
    async fn rejected_author_does_not_prevent_a_later_legitimate_run() {
        let github = TestGitHub::new();
        let automator = ReleaseAutomator::new(AutomatorConfig::default(), &github);
        let _ = automator
            .automate(
                "testorg",
                "testrepo",
                &event_by(serde_json::json!("octocat")),
                "c",
            )
            .await;

        automator
            .automate(
                "testorg",
                "testrepo",
                &event_by(serde_json::json!("release-regent[bot]")),
                "c",
            )
            .await
            .expect("legitimate run after a rejection must succeed");

        assert_eq!(github.created_tags().await.len(), 1);
    }
}
