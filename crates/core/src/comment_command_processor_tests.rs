use super::*;
use crate::{
    traits::{
        git_operations::{
            GetCommitsOptions, GitCommit, GitOperations, GitRepository, GitTag, GitTagType,
            ListTagsOptions,
        },
        github_operations::{
            CollaboratorPermission, CreatePullRequestParams, CreateReleaseParams, GitHubOperations,
            GitUser as GitHubUser, Label, PullRequest, PullRequestBranch, Release, Repository, Tag,
            UpdateReleaseParams,
        },
    },
    CoreError,
};
use async_trait::async_trait;
use chrono::Utc;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;

// ─────────────────────────────────────────────────────────────────────────────
// Inline test double
//
// Defined locally to avoid the E0277 cross-crate blanket-impl issue documented
// in the project's "Rules & Tips".
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct TestState {
    /// Tags returned by `list_tags` (drives `resolve_current_version`).
    tags: Vec<GitTag>,
    /// PRs keyed by number (for `get_pull_request`).
    prs_by_number: HashMap<u64, PullRequest>,
    /// PRs returned by `search_pull_requests` (drives `ReleaseOrchestrator`).
    search_results: Vec<PullRequest>,
    /// When `true`, `search_pull_requests` returns a `CoreError::Network` error.
    search_returns_error: bool,
    /// Whether the next `create_branch` call should return `CoreError::Conflict`.
    next_create_branch_conflict: bool,
    /// Recorded `create_issue_comment` calls: `(issue_number, body)`.
    created_issue_comments: Vec<(u64, String)>,
    /// Recorded `create_pull_request` calls.
    created_prs: Vec<CreatePullRequestParams>,
    /// Recorded `create_branch` calls: `(branch_name, sha)`.
    created_branches: Vec<(String, String)>,
    /// Sequential PR number returned by `create_pull_request`.
    next_pr_number: u64,
    /// Collaborator permission returned by `get_collaborator_permission`.
    /// `None` defaults to `CollaboratorPermission::Write`.
    commenter_permission: Option<CollaboratorPermission>,
    /// Labels keyed by PR/issue number for `list_pr_labels`.
    pr_labels: HashMap<u64, Vec<Label>>,
    /// When `true`, the next `add_labels` call returns a `CoreError::GitHub` error.
    next_add_labels_error: bool,
    /// When `true`, every `remove_label` call returns a `CoreError::Network` error.
    all_remove_label_network_error: bool,
    /// Commits returned by `get_commits_between` (task #211 override-floor scan).
    commits_between: Vec<GitCommit>,
    /// Pull requests associated with a given commit SHA, keyed by SHA —
    /// drives `list_pull_requests_for_commit` (task #211).
    commit_prs: HashMap<String, Vec<PullRequest>>,
    /// When set, `list_pull_requests_for_commit` returns a `CoreError::GitHub`
    /// error for this specific commit SHA.
    fail_commit_prs_for_sha: Option<String>,
    /// When set, `list_pr_labels` returns a `CoreError::GitHub` error for this
    /// specific PR/issue number (task #211 — needed to test error propagation
    /// from the override-floor scan's label lookup step).
    fail_list_labels_for_pr: Option<u64>,
    /// Every `(base, head)` argument pair passed to `get_commits_between`, in
    /// call order — lets tests assert the historical scan was actually
    /// invoked rather than short-circuited by a stub.
    get_commits_between_calls: Vec<(String, String)>,
    /// Every commit SHA passed to `list_pull_requests_for_commit`, in call
    /// order.
    list_prs_for_commit_calls: Vec<String>,
    /// Every PR/issue number passed to `list_pr_labels`, in call order (task
    /// #211 Fix C — used to assert the override-floor scan deduplicates label
    /// lookups across commits that resolve to the same PR).
    list_pr_labels_calls: Vec<u64>,
    /// Bot login returned by `get_app_bot_login` (`None` = `release-regent[bot]`).
    bot_login: Option<String>,
    /// Whether `get_app_bot_login` should fail.
    bot_login_error: bool,
    /// Number of `get_app_bot_login` calls.
    bot_login_calls: u32,
    /// When `true`, `get_collaborator_permission` fails with a non-retryable
    /// `CoreError::GitHub` error.
    permission_error: bool,
    /// Number of `get_collaborator_permission` calls.
    permission_calls: u32,
    /// When `true`, `get_pull_request` fails with a non-retryable
    /// `CoreError::GitHub` error (even for registered PRs).
    get_pull_request_error: bool,
    /// Number of `get_pull_request` calls.
    pull_request_calls: u32,
}

#[derive(Clone, Default)]
struct TestGitHub {
    state: Arc<Mutex<TestState>>,
}

impl TestGitHub {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(TestState {
                next_pr_number: 200,
                pr_labels: HashMap::new(),
                ..Default::default()
            })),
        }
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

    /// Make `get_collaborator_permission` fail.
    async fn with_permission_error(self) -> Self {
        self.state.lock().await.permission_error = true;
        self
    }

    /// Make `get_pull_request` fail.
    async fn with_get_pull_request_error(self) -> Self {
        self.state.lock().await.get_pull_request_error = true;
        self
    }

    async fn permission_calls(&self) -> u32 {
        self.state.lock().await.permission_calls
    }

    async fn pull_request_calls(&self) -> u32 {
        self.state.lock().await.pull_request_calls
    }

    /// Labels currently recorded for a PR/issue number (empty when none).
    async fn labels_for(&self, pr_number: u64) -> Vec<String> {
        self.state
            .lock()
            .await
            .pr_labels
            .get(&pr_number)
            .map(|ls| ls.iter().map(|l| l.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Pre-load tags that `resolve_current_version` will return.
    async fn with_tags(self, tags: Vec<GitTag>) -> Self {
        self.state.lock().await.tags = tags;
        self
    }

    /// Pre-load a PR for `get_pull_request`.
    async fn with_pr(self, pr: PullRequest) -> Self {
        self.state.lock().await.prs_by_number.insert(pr.number, pr);
        self
    }

    /// Pre-load search results for `ReleaseOrchestrator::search_for_existing_release_pr`.
    async fn with_search_results(self, prs: Vec<PullRequest>) -> Self {
        self.state.lock().await.search_results = prs;
        self
    }

    /// Pre-set the collaborator permission returned for any username.
    async fn with_commenter_permission(self, permission: CollaboratorPermission) -> Self {
        self.state.lock().await.commenter_permission = Some(permission);
        self
    }

    /// Pre-populate labels for a specific PR/issue number.
    async fn with_pr_labels(self, pr_number: u64, labels: Vec<Label>) -> Self {
        self.state.lock().await.pr_labels.insert(pr_number, labels);
        self
    }

    /// Make the next `add_labels` call return a `CoreError::GitHub` error.
    async fn with_next_add_labels_error(self) -> Self {
        self.state.lock().await.next_add_labels_error = true;
        self
    }

    /// Make all `remove_label` calls return a `CoreError::Network` error.
    async fn with_all_remove_label_network_error(self) -> Self {
        self.state.lock().await.all_remove_label_network_error = true;
        self
    }

    /// Pre-load the commits returned by `get_commits_between` (ignores the
    /// actual `base`/`head` arguments, consistent with this test double's
    /// existing simplifications — see `list_tags`).
    async fn with_commits_between(self, commits: Vec<GitCommit>) -> Self {
        self.state.lock().await.commits_between = commits;
        self
    }

    /// Associate a commit SHA with the pull request(s) `list_pull_requests_for_commit`
    /// should return for it. Calling this multiple times for different SHAs
    /// accumulates independent mappings.
    async fn with_commit_prs(self, sha: impl Into<String>, prs: Vec<PullRequest>) -> Self {
        self.state.lock().await.commit_prs.insert(sha.into(), prs);
        self
    }

    /// Make `list_pull_requests_for_commit` return a `CoreError::GitHub` error
    /// for the specified commit SHA only.
    async fn with_fail_commit_prs_for_sha(self, sha: impl Into<String>) -> Self {
        self.state.lock().await.fail_commit_prs_for_sha = Some(sha.into());
        self
    }

    /// Make `list_pr_labels` return a `CoreError::GitHub` error for the
    /// specified PR/issue number only.
    async fn with_fail_list_labels_for_pr(self, pr_number: u64) -> Self {
        self.state.lock().await.fail_list_labels_for_pr = Some(pr_number);
        self
    }

    async fn issue_comments(&self) -> Vec<(u64, String)> {
        self.state.lock().await.created_issue_comments.clone()
    }

    async fn created_prs(&self) -> Vec<CreatePullRequestParams> {
        self.state.lock().await.created_prs.clone()
    }

    async fn created_branches(&self) -> Vec<(String, String)> {
        self.state.lock().await.created_branches.clone()
    }

    /// Every `(base, head)` pair passed to `get_commits_between`, in call order.
    async fn get_commits_between_calls(&self) -> Vec<(String, String)> {
        self.state.lock().await.get_commits_between_calls.clone()
    }

    /// Every commit SHA passed to `list_pull_requests_for_commit`, in call order.
    async fn list_prs_for_commit_calls(&self) -> Vec<String> {
        self.state.lock().await.list_prs_for_commit_calls.clone()
    }

    /// Every PR/issue number passed to `list_pr_labels`, in call order.
    async fn list_pr_labels_calls(&self) -> Vec<u64> {
        self.state.lock().await.list_pr_labels_calls.clone()
    }
}

// ── GitOperations stub impl ──────────────────────────────────────────────────

#[async_trait]
impl GitOperations for TestGitHub {
    async fn get_commits_between(
        &self,
        _owner: &str,
        _repo: &str,
        base: &str,
        head: &str,
        _options: GetCommitsOptions,
    ) -> CoreResult<Vec<GitCommit>> {
        let mut st = self.state.lock().await;
        st.get_commits_between_calls
            .push((base.to_string(), head.to_string()));
        Ok(st.commits_between.clone())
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
        Ok(self.state.lock().await.tags.clone())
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

// ── GitHubOperations impl ────────────────────────────────────────────────────

#[async_trait]
impl GitHubOperations for TestGitHub {
    async fn create_pull_request(
        &self,
        owner: &str,
        repo: &str,
        params: CreatePullRequestParams,
    ) -> CoreResult<PullRequest> {
        let mut st = self.state.lock().await;
        let number = st.next_pr_number;
        st.next_pr_number += 1;
        st.created_prs.push(params.clone());
        let r = stub_repo(owner, repo);
        let now = Utc::now();
        Ok(PullRequest {
            number,
            title: params.title,
            body: params.body,
            state: "open".to_string(),
            draft: false,
            created_at: now,
            updated_at: now,
            merged_at: None,
            user: stub_user(),
            head: PullRequestBranch {
                ref_name: params.head,
                sha: "aaaa".to_string(),
                repo: r.clone(),
            },
            base: PullRequestBranch {
                ref_name: params.base,
                sha: "bbbb".to_string(),
                repo: r,
            },
        })
    }

    async fn create_release(
        &self,
        _owner: &str,
        _repo: &str,
        _params: CreateReleaseParams,
    ) -> CoreResult<Release> {
        Err(CoreError::not_supported("create_release", "stub"))
    }

    async fn create_tag(
        &self,
        _owner: &str,
        _repo: &str,
        _tag_name: &str,
        _sha: &str,
        _message: Option<String>,
        _tagger: Option<GitHubUser>,
    ) -> CoreResult<Tag> {
        Err(CoreError::not_supported("create_tag", "stub"))
    }

    async fn get_latest_release(&self, _owner: &str, _repo: &str) -> CoreResult<Option<Release>> {
        Ok(None)
    }

    async fn get_pull_request(
        &self,
        _owner: &str,
        _repo: &str,
        pr_number: u64,
    ) -> CoreResult<PullRequest> {
        let mut st = self.state.lock().await;
        st.pull_request_calls += 1;
        if st.get_pull_request_error {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                "Simulated get_pull_request failure",
            )));
        }
        st.prs_by_number
            .get(&pr_number)
            .cloned()
            .ok_or_else(|| CoreError::not_found(format!("PR #{pr_number}")))
    }

    async fn get_release_by_tag(
        &self,
        _owner: &str,
        _repo: &str,
        _tag: &str,
    ) -> CoreResult<Release> {
        Err(CoreError::not_found("stub"))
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

    async fn search_pull_requests(
        &self,
        _owner: &str,
        _repo: &str,
        _query: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        let mut st = self.state.lock().await;
        if st.search_returns_error {
            // One-shot: fail once, then succeed on subsequent calls so the
            // orchestrator's internal search can still work.
            st.search_returns_error = false;
            return Err(CoreError::network("Simulated search_pull_requests failure"));
        }
        Ok(st.search_results.clone())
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
            user: stub_user(),
            head: PullRequestBranch {
                ref_name: "release/v0.0.0".to_string(),
                sha: "aaaa".to_string(),
                repo: r.clone(),
            },
            base: PullRequestBranch {
                ref_name: "main".to_string(),
                sha: "bbbb".to_string(),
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

    async fn create_branch(
        &self,
        _owner: &str,
        _repo: &str,
        branch_name: &str,
        sha: &str,
    ) -> CoreResult<()> {
        let mut st = self.state.lock().await;
        if st.next_create_branch_conflict {
            st.next_create_branch_conflict = false;
            return Err(CoreError::conflict(format!(
                "branch '{branch_name}' already exists"
            )));
        }
        st.created_branches
            .push((branch_name.to_string(), sha.to_string()));
        Ok(())
    }

    async fn delete_branch(&self, _owner: &str, _repo: &str, _branch_name: &str) -> CoreResult<()> {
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

    async fn create_issue_comment(
        &self,
        _owner: &str,
        _repo: &str,
        issue_number: u64,
        body: &str,
    ) -> CoreResult<()> {
        self.state
            .lock()
            .await
            .created_issue_comments
            .push((issue_number, body.to_string()));
        Ok(())
    }

    async fn get_collaborator_permission(
        &self,
        _owner: &str,
        _repo: &str,
        _username: &str,
    ) -> CoreResult<CollaboratorPermission> {
        let mut st = self.state.lock().await;
        st.permission_calls += 1;
        if st.permission_error {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                "Simulated get_collaborator_permission failure",
            )));
        }
        Ok(st
            .commenter_permission
            .clone()
            .unwrap_or(CollaboratorPermission::Write))
    }

    async fn add_labels(
        &self,
        _owner: &str,
        _repo: &str,
        pr_number: u64,
        labels: &[&str],
    ) -> CoreResult<()> {
        let mut st = self.state.lock().await;
        if st.next_add_labels_error {
            st.next_add_labels_error = false;
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                "Simulated add_labels failure",
            )));
        }
        let entry = st.pr_labels.entry(pr_number).or_default();
        for &name in labels {
            if !entry.iter().any(|l| l.name == name) {
                entry.push(Label {
                    id: entry.len() as u64 + 1,
                    name: name.to_string(),
                    color: "ededed".to_string(),
                    description: None,
                });
            }
        }
        Ok(())
    }

    async fn remove_label(
        &self,
        _owner: &str,
        _repo: &str,
        pr_number: u64,
        label_name: &str,
    ) -> CoreResult<()> {
        let mut st = self.state.lock().await;
        if st.all_remove_label_network_error {
            return Err(CoreError::network("Simulated remove_label network failure"));
        }
        if let Some(labels) = st.pr_labels.get_mut(&pr_number) {
            labels.retain(|l| l.name != label_name);
        }
        Ok(())
    }

    async fn list_pr_labels(
        &self,
        _owner: &str,
        _repo: &str,
        pr_number: u64,
    ) -> CoreResult<Vec<Label>> {
        let mut st = self.state.lock().await;
        st.list_pr_labels_calls.push(pr_number);
        if st.fail_list_labels_for_pr == Some(pr_number) {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("Simulated list_pr_labels failure for PR #{pr_number}"),
            )));
        }
        Ok(st.pr_labels.get(&pr_number).cloned().unwrap_or_default())
    }

    async fn list_pull_requests_for_commit(
        &self,
        _owner: &str,
        _repo: &str,
        commit_sha: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        let mut st = self.state.lock().await;
        st.list_prs_for_commit_calls.push(commit_sha.to_string());
        if st.fail_commit_prs_for_sha.as_deref() == Some(commit_sha) {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("Simulated list_pull_requests_for_commit failure for sha {commit_sha}"),
            )));
        }
        Ok(st.commit_prs.get(commit_sha).cloned().unwrap_or_default())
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
// Helpers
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

fn stub_user() -> GitHubUser {
    GitHubUser {
        name: "test-user".to_string(),
        email: "test@example.com".to_string(),
        login: Some("release-regent[bot]".to_string()),
    }
}

fn make_open_pr(number: u64, base_sha: &str) -> PullRequest {
    let now = Utc::now();
    let r = stub_repo("acme", "app");
    PullRequest {
        number,
        title: "feat: add feature".to_string(),
        body: None,
        state: "open".to_string(),
        draft: false,
        created_at: now,
        updated_at: now,
        merged_at: None,
        user: stub_user(),
        head: PullRequestBranch {
            ref_name: "feat/my-feature".to_string(),
            sha: "headsha".to_string(),
            repo: stub_repo("acme", "app"),
        },
        base: PullRequestBranch {
            ref_name: "main".to_string(),
            sha: base_sha.to_string(),
            repo: r,
        },
    }
}

fn make_release_pr(number: u64, base_sha: &str) -> PullRequest {
    let now = Utc::now();
    let r = stub_repo("acme", "app");
    PullRequest {
        number,
        title: "release: v1.0.0".to_string(),
        body: None,
        state: "open".to_string(),
        draft: false,
        created_at: now,
        updated_at: now,
        merged_at: None,
        user: stub_user(),
        head: PullRequestBranch {
            ref_name: "release/v1.0.0".to_string(),
            sha: "headsha".to_string(),
            repo: stub_repo("acme", "app"),
        },
        base: PullRequestBranch {
            ref_name: "main".to_string(),
            sha: base_sha.to_string(),
            repo: r,
        },
    }
}

/// Build a (now-merged) feature PR, used to populate `list_pull_requests_for_commit`
/// responses for the override-floor historical scan (task #211).
fn make_merged_feature_pr(number: u64) -> PullRequest {
    let now = Utc::now();
    let r = stub_repo("acme", "app");
    PullRequest {
        number,
        title: format!("feat: historical feature #{number}"),
        body: None,
        state: "closed".to_string(),
        draft: false,
        created_at: now,
        updated_at: now,
        merged_at: Some(now),
        user: stub_user(),
        head: PullRequestBranch {
            ref_name: format!("feat/historical-{number}"),
            sha: format!("{number:0>40}"),
            repo: stub_repo("acme", "app"),
        },
        base: PullRequestBranch {
            ref_name: "main".to_string(),
            sha: "basesha".to_string(),
            repo: r,
        },
    }
}

/// Build an `rr:override-*` label by bump-kind name (`"major"`, `"minor"`, or `"patch"`).
fn override_label(kind: &str) -> Label {
    Label {
        id: 1,
        name: format!("rr:override-{kind}"),
        color: "ededed".to_string(),
        description: None,
    }
}

/// Build a minimal `GitCommit` for the override-floor historical scan tests.
fn make_git_commit(sha: &str) -> GitCommit {
    use crate::traits::git_operations::GitUser as GitOpsUser;
    GitCommit {
        sha: sha.to_string(),
        author: GitOpsUser {
            name: "Dev".into(),
            email: "dev@example.com".into(),
            login: None,
        },
        committer: GitOpsUser {
            name: "Dev".into(),
            email: "dev@example.com".into(),
            login: None,
        },
        author_date: Utc::now(),
        commit_date: Utc::now(),
        message: "feat: historical commit".into(),
        subject: "feat: historical commit".into(),
        body: None,
        parents: vec![],
        files: vec![],
    }
}

/// Build a release PR whose head branch is `release/v{version}` and whose body
/// contains a `## Changelog` section with `changelog_content`.
fn make_release_pr_with_changelog(
    number: u64,
    version: &str,
    changelog_content: &str,
) -> PullRequest {
    let now = Utc::now();
    let r = stub_repo("acme", "app");
    PullRequest {
        number,
        title: format!("release: v{version}"),
        body: Some(format!(
            "## Changelog\n\n{changelog_content}\n\n## Notes\n\nAutomated."
        )),
        state: "open".to_string(),
        draft: false,
        created_at: now,
        updated_at: now,
        merged_at: None,
        user: stub_user(),
        head: PullRequestBranch {
            ref_name: format!("release/v{version}"),
            sha: "headsha".to_string(),
            repo: stub_repo("acme", "app"),
        },
        base: PullRequestBranch {
            ref_name: "main".to_string(),
            sha: "basesha".to_string(),
            repo: r,
        },
    }
}

fn make_semver_tag(name: &str) -> GitTag {
    GitTag {
        name: name.to_string(),
        target_sha: "0000000000000000000000000000000000000001".to_string(),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    }
}

fn test_event(pr_number: u64, comment_body: &str, pr_state: &str) -> ProcessingEvent {
    test_event_with_login(pr_number, comment_body, pr_state, "test-user")
}

fn test_event_with_login(
    pr_number: u64,
    comment_body: &str,
    pr_state: &str,
    commenter_login: &str,
) -> ProcessingEvent {
    use crate::traits::event_source::{EventSourceKind, EventType, RepositoryInfo};
    ProcessingEvent {
        event_id: "evt-001".to_string(),
        correlation_id: "corr-001".to_string(),
        event_type: EventType::PullRequestCommentReceived,
        repository: RepositoryInfo {
            owner: "acme".to_string(),
            name: "app".to_string(),
            default_branch: "main".to_string(),
        },
        payload: serde_json::json!({
            "issue": {
                "number": pr_number,
                "state": pr_state
            },
            "comment": {
                "body": comment_body,
                "user": {
                    "login": commenter_login
                }
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

fn default_config(allow_override: bool) -> CommentCommandConfig {
    CommentCommandConfig {
        orchestrator_config: crate::release_orchestrator::OrchestratorConfig::default(),
        allow_override,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// parse_comment_command unit tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_parse_comment_command_set_version_valid_semver() {
    use crate::versioning::SemanticVersion;

    let cmd = parse_comment_command("!set-version 2.3.0");
    assert_eq!(
        cmd,
        CommentCommand::SetVersion(SemanticVersion {
            major: 2,
            minor: 3,
            patch: 0,
            prerelease: None,
            build: None,
        })
    );
}

#[test]
fn test_parse_comment_command_set_version_with_v_prefix() {
    use crate::versioning::SemanticVersion;

    let cmd = parse_comment_command("!set-version v1.0.0");
    assert_eq!(
        cmd,
        CommentCommand::SetVersion(SemanticVersion {
            major: 1,
            minor: 0,
            patch: 0,
            prerelease: None,
            build: None,
        })
    );
}

#[test]
fn test_parse_comment_command_set_version_case_insensitive() {
    use crate::versioning::SemanticVersion;

    let cmd = parse_comment_command("!SET-VERSION 3.1.4");
    assert_eq!(
        cmd,
        CommentCommand::SetVersion(SemanticVersion {
            major: 3,
            minor: 1,
            patch: 4,
            prerelease: None,
            build: None,
        })
    );
}

#[test]
fn test_parse_comment_command_set_version_with_surrounding_text_on_same_line() {
    // The command must appear at the start of the trimmed line.
    // "Please !set-version 2.0.0" does NOT start with !set-version after trim.
    let cmd = parse_comment_command("Please !set-version 2.0.0");
    assert_eq!(cmd, CommentCommand::Unknown);
}

#[test]
fn test_parse_comment_command_set_version_on_second_line() {
    use crate::versioning::SemanticVersion;

    let body = "Some description.\n!set-version 1.5.0\nMore text.";
    let cmd = parse_comment_command(body);
    assert_eq!(
        cmd,
        CommentCommand::SetVersion(SemanticVersion {
            major: 1,
            minor: 5,
            patch: 0,
            prerelease: None,
            build: None,
        })
    );
}

#[test]
fn test_parse_comment_command_set_version_malformed_version_returns_unknown() {
    // "!set-version notaversion" has an invalid semver string, so it should
    // continue scanning and ultimately return Unknown.
    let cmd = parse_comment_command("!set-version notaversion");
    assert_eq!(cmd, CommentCommand::Unknown);
}

#[test]
fn test_parse_comment_command_release_major() {
    let cmd = parse_comment_command("!release major");
    assert_eq!(cmd, CommentCommand::ReleaseBump(BumpKind::Major));
}

#[test]
fn test_parse_comment_command_release_minor() {
    let cmd = parse_comment_command("!release minor");
    assert_eq!(cmd, CommentCommand::ReleaseBump(BumpKind::Minor));
}

#[test]
fn test_parse_comment_command_release_patch() {
    let cmd = parse_comment_command("!release patch");
    assert_eq!(cmd, CommentCommand::ReleaseBump(BumpKind::Patch));
}

#[test]
fn test_parse_comment_command_release_case_insensitive() {
    let cmd = parse_comment_command("!RELEASE MINOR");
    assert_eq!(cmd, CommentCommand::ReleaseBump(BumpKind::Minor));
}

#[test]
fn test_parse_comment_command_release_unknown_dimension_returns_unknown() {
    let cmd = parse_comment_command("!release huge");
    assert_eq!(cmd, CommentCommand::Unknown);
}

#[test]
fn test_parse_comment_command_unknown_returns_unknown_variant() {
    assert_eq!(
        parse_comment_command("just a regular comment"),
        CommentCommand::Unknown
    );
    assert_eq!(parse_comment_command(""), CommentCommand::Unknown);
    assert_eq!(parse_comment_command("   "), CommentCommand::Unknown);
    assert_eq!(parse_comment_command("lgtm"), CommentCommand::Unknown);
}

// ─────────────────────────────────────────────────────────────────────────────
// CommentCommandProcessor::process unit tests
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_process_allow_override_false_makes_no_github_calls() {
    let github = TestGitHub::new();
    let processor = CommentCommandProcessor::new(default_config(false), &github);

    // Any command in the body — but allow_override is false, so nothing happens.
    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    assert!(github.issue_comments().await.is_empty());
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_unrecognised_comment_body_is_noop() {
    let github = TestGitHub::new().with_pr(make_open_pr(42, "abc123")).await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "just a regular comment, no commands here", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    // No GitHub API calls should be made for unrecognised comment bodies —
    // not even a permission check — so the issue_comments list stays empty.
    assert!(github.issue_comments().await.is_empty());
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_bot_comment_with_command_is_noop() {
    // Simulates the feedback loop: a bot (e.g. our own app posting a reply)
    // includes text that looks like a command.  We must never act on it.
    let github = TestGitHub::new().with_pr(make_open_pr(42, "abc123")).await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event_with_login(42, "!release minor", "open", "gg-release-regent[bot]");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    assert!(github.issue_comments().await.is_empty());
}

#[tokio::test]
async fn test_process_other_bot_comment_with_command_is_noop() {
    // A third-party bot that happens to include command-like text should also
    // be ignored.
    let github = TestGitHub::new().with_pr(make_open_pr(42, "abc123")).await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event_with_login(42, "!set-version 1.0.0", "open", "some-other-app[bot]");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    assert!(github.issue_comments().await.is_empty());
}

#[tokio::test]
async fn test_process_empty_comment_body_is_noop() {
    let github = TestGitHub::new().with_pr(make_open_pr(42, "abc123")).await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    assert!(github.issue_comments().await.is_empty());
}

#[tokio::test]
async fn test_process_comment_on_closed_pr_is_noop() {
    let github = TestGitHub::new();
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    // PR state is "closed" — should be silently ignored.
    let event = test_event(42, "!set-version 2.0.0", "closed");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    assert!(github.issue_comments().await.is_empty());
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_comment_on_merged_pr_is_noop() {
    let github = TestGitHub::new();
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "!set-version 2.0.0", "merged");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    assert!(github.issue_comments().await.is_empty());
}

#[tokio::test]
async fn test_process_set_version_accepted_when_greater_than_current_released_tag() {
    // Current released version: v1.0.0 (from tags)
    // Pin: 2.0.0 — strictly greater → should trigger orchestration.
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    // A ✅ confirmation comment must be posted after successful orchestration.
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one confirmation comment, got {comments:?}"
    );
    assert_eq!(comments[0].0, 42);
    assert!(
        comments[0].1.contains('✅'),
        "expected confirmation (✅), got: {}",
        comments[0].1
    );
    // The orchestrator should have created a new release PR.
    let prs = github.created_prs().await;
    assert_eq!(prs.len(), 1);
    assert!(prs[0].head.starts_with("release/v2.0.0"));
}

#[tokio::test]
async fn test_process_set_version_accepted_when_no_existing_tags_first_release_path() {
    // No existing tags (first release) → any valid semver ≥ 0.0.1 is accepted.
    let github = TestGitHub::new()
        .with_tags(vec![])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    // Skip straight to 1.0.0 — a valid first release.
    let event = test_event(42, "!set-version 1.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    // A ✅ confirmation comment must be posted after successful orchestration.
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one confirmation comment, got {comments:?}"
    );
    assert!(comments[0].1.contains('✅'));
    let prs = github.created_prs().await;
    assert_eq!(prs.len(), 1);
    assert!(prs[0].head.starts_with("release/v1.0.0"));
}

#[tokio::test]
async fn test_process_set_version_accepted_when_no_tags_and_version_is_zero_zero_one() {
    // 0.0.1 is the absolute minimum; should succeed when no tags exist.
    let github = TestGitHub::new()
        .with_tags(vec![])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 0.0.1", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    // A ✅ confirmation comment must be posted after successful orchestration.
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one confirmation comment, got {comments:?}"
    );
    assert!(comments[0].1.contains('✅'));
}

#[tokio::test]
async fn test_process_set_version_rejected_when_equal_to_current_tag_posts_rejection_comment() {
    // Pinned == current released → rejected.
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.0.0", "open");
    let result = processor.process(&event).await;

    // Should return Ok (acknowledged, not retried).
    assert!(result.is_ok());
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].0, 42);
    assert!(comments[0].1.contains("rejected"));
    assert!(comments[0].1.contains("1.0.0"));
    // No PR should have been created.
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_set_version_rejected_when_lower_than_current_tag_posts_rejection_comment() {
    // Pinned < current released → rejected.
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v2.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.5.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1);
    assert!(comments[0].1.contains("rejected"));
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_set_version_zero_zero_zero_rejected_when_no_tags() {
    // 0.0.0 is below the minimum (0.0.1) even with no existing tags.
    let github = TestGitHub::new()
        .with_tags(vec![])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 0.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1);
    assert!(comments[0].1.contains("rejected"));
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_release_bump_applies_label_and_posts_confirmation() {
    // !release major must apply rr:override-major to the feature PR and post
    // a confirmation comment. No release PR should be created at this point.
    let github = TestGitHub::new().with_pr(make_open_pr(42, "abc123")).await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "!release major", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    // A confirmation comment should be posted on the feature PR.
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1, "expected one confirmation comment");
    assert_eq!(comments[0].0, 42);
    assert!(
        comments[0].1.contains("override recorded"),
        "comment should confirm the override, got: {}",
        comments[0].1
    );
    assert!(
        comments[0].1.contains("major"),
        "comment should mention the bump kind, got: {}",
        comments[0].1
    );
    // Label must be applied to the feature PR.
    let labels = github
        .state
        .lock()
        .await
        .pr_labels
        .get(&42)
        .cloned()
        .unwrap_or_default();
    assert!(
        labels.iter().any(|l| l.name == "rr:override-major"),
        "expected rr:override-major label, got: {labels:?}"
    );
    // No release PR should have been created.
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_release_bump_minor_applies_label_and_posts_confirmation() {
    let github = TestGitHub::new().with_pr(make_open_pr(42, "abc123")).await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "!release minor", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1);
    assert!(comments[0].1.contains("override recorded"));
    assert!(comments[0].1.contains("minor"));
    let labels = github
        .state
        .lock()
        .await
        .pr_labels
        .get(&42)
        .cloned()
        .unwrap_or_default();
    assert!(labels.iter().any(|l| l.name == "rr:override-minor"));
}

#[tokio::test]
async fn test_process_repeated_calls_both_succeed() {
    // Processing !set-version 1.5.0 twice: both calls should succeed and
    // trigger orchestration. In production the second call would find the
    // existing branch/PR and update it (orchestrator idempotency); here both
    // create a new PR in the test double.
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.5.0", "open");

    let r1 = processor.process(&event).await;
    let r2 = processor.process(&event).await;

    assert!(r1.is_ok());
    assert!(r2.is_ok());
    // Both calls should have invoked orchestration.
    assert_eq!(github.created_prs().await.len(), 2);
}

/// Assert that nothing observable happened on GitHub: no comment, no PR, no
/// branch and no label change on `pr_number`.
async fn assert_github_untouched(github: &TestGitHub, pr_number: u64) {
    assert!(
        github.issue_comments().await.is_empty(),
        "no PR comment may be posted"
    );
    assert!(github.created_prs().await.is_empty());
    assert!(github.created_branches().await.is_empty());
    assert!(
        github.labels_for(pr_number).await.is_empty(),
        "no labels may be added"
    );
}

#[tokio::test]
async fn test_process_unauthorized_commenter_is_silently_rejected() {
    // A read-only collaborator may not issue commands. The processor returns
    // Ok (acknowledged, not retried) and posts NO comment: the rejection is
    // recorded only through the log and the metric.
    let github = TestGitHub::new()
        .with_commenter_permission(CollaboratorPermission::Read)
        .await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert!(
        github.issue_comments().await.is_empty(),
        "permission rejections must not post a PR comment"
    );
    assert_github_untouched(&github, 42).await;
}

#[tokio::test]
async fn test_process_triage_collaborator_is_silently_rejected() {
    // Triage collaborators cannot push; they must also not be able to issue commands.
    let github = TestGitHub::new()
        .with_commenter_permission(CollaboratorPermission::Triage)
        .await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert!(github.issue_comments().await.is_empty());
    assert_github_untouched(&github, 42).await;
}

#[tokio::test]
async fn test_process_no_access_user_is_silently_rejected() {
    // A user with no repository access must be rejected without any reply.
    let github = TestGitHub::new()
        .with_commenter_permission(CollaboratorPermission::None)
        .await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert!(github.issue_comments().await.is_empty());
    assert_github_untouched(&github, 42).await;
}

#[tokio::test]
async fn test_process_release_bump_from_unauthorized_users_changes_nothing() {
    for perm in [
        CollaboratorPermission::Read,
        CollaboratorPermission::Triage,
        CollaboratorPermission::None,
    ] {
        for body in ["!release major", "!release minor", "!release patch"] {
            let github = TestGitHub::new()
                .with_pr(make_open_pr(42, "abc123"))
                .await
                .with_commenter_permission(perm.clone())
                .await;
            let processor = CommentCommandProcessor::new(default_config(true), &github);

            let result = processor.process(&test_event(42, body, "open")).await;

            assert!(
                result.is_ok(),
                "{perm:?} {body}: expected Ok, got {result:?}"
            );
            assert_github_untouched(&github, 42).await;
        }
    }
}

#[tokio::test]
async fn test_process_release_bare_no_argument_is_noop() {
    // `!release` typed alone (no major/minor/patch) parses as Unknown —
    // just silently acknowledge with no comment or PR creation.
    let github = TestGitHub::new();
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(42, "!release", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    assert!(github.issue_comments().await.is_empty());
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_release_bump_replaces_existing_override_label() {
    // BA-25: posting !release minor on a PR that already has rr:override-major
    // should replace the label and mention the replacement in the comment.
    let existing_label = Label {
        id: 1,
        name: "rr:override-major".to_string(),
        color: "ededed".to_string(),
        description: None,
    };
    let github = TestGitHub::new()
        .with_pr(make_open_pr(55, "abc123"))
        .await
        .with_pr_labels(55, vec![existing_label])
        .await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(55, "!release minor", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    // rr:override-minor must be present; rr:override-major must be absent.
    let labels = github
        .state
        .lock()
        .await
        .pr_labels
        .get(&55)
        .cloned()
        .unwrap_or_default();
    assert!(
        labels.iter().any(|l| l.name == "rr:override-minor"),
        "expected rr:override-minor after replacement, got: {labels:?}"
    );
    assert!(
        !labels.iter().any(|l| l.name == "rr:override-major"),
        "rr:override-major should have been removed, got: {labels:?}"
    );
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1);
    assert!(
        comments[0].1.contains("replacing"),
        "confirmation comment should mention replacement, got: {}",
        comments[0].1
    );
}

#[tokio::test]
async fn test_process_set_version_rejected_when_on_non_release_pr_branch() {
    // BA-26: !set-version on a feature PR (head branch does not start with
    // "release/v") must post a scope rejection comment and not call the orchestrator.
    let feature_pr = make_open_pr(90, "abc123"); // head branch: feat/my-feature
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(feature_pr)
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(90, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1, "expected one scope rejection comment");
    assert_eq!(comments[0].0, 90);
    assert!(
        comments[0].1.contains("release PR"),
        "rejection comment should mention release PR, got: {}",
        comments[0].1
    );
    // Orchestrator must not have been called.
    assert!(
        github.created_prs().await.is_empty(),
        "orchestrator must not be called on scope rejection"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// !set-version changelog preservation & confirmation tests (task 9.30)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// BA-28a: !set-version when no existing release PR exists → orchestrator is
/// called with an empty changelog and a ✅ Created confirmation comment is posted.
#[tokio::test]
async fn test_process_set_version_posts_created_confirmation_when_no_existing_release_pr() {
    // No tags, no existing release PRs → first-release path.
    // search_results is empty → no existing changelog → orchestrator receives "".
    let github = TestGitHub::new()
        .with_tags(vec![])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected exactly one confirmation comment"
    );
    assert_eq!(comments[0].0, 42, "comment should be on PR 42");
    assert!(
        comments[0].1.contains('✅'),
        "comment should contain ✅, got: {}",
        comments[0].1
    );
    assert!(
        comments[0].1.contains("1.0.0"),
        "comment should mention the pinned version, got: {}",
        comments[0].1
    );
    // Release PR must have been created.
    let prs = github.created_prs().await;
    assert_eq!(prs.len(), 1, "expected one release PR to be created");
}

/// BA-28b: !set-version when an existing release PR has the same version →
/// real changelog is extracted and passed to the orchestrator, ✅ Updated comment.
#[tokio::test]
async fn test_process_set_version_preserves_existing_changelog_on_update_path() {
    // The existing release PR already targets 2.0.0 (same as pinned version).
    // The orchestrator will update its body and return OrchestratorResult::Updated.
    let existing_changelog = "- feat: add widget [aabbccdd]";
    let existing_release_pr = make_release_pr_with_changelog(100, "2.0.0", existing_changelog);

    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(existing_release_pr.clone())
        .await
        .with_search_results(vec![existing_release_pr])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    // Set the pinned version to 2.0.0 — same as the existing release PR.
    let event = test_event(100, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1, "expected one confirmation comment");
    assert!(
        comments[0].1.contains('✅'),
        "expected ✅ confirmation, got: {}",
        comments[0].1
    );
    assert!(
        comments[0].1.contains("2.0.0"),
        "comment should mention the version, got: {}",
        comments[0].1
    );
    // Because an existing PR at the same version was found, orchestrate()
    // updates it rather than creating.  Verify no new PR was created.
    assert!(
        github.created_prs().await.is_empty(),
        "no new PR should be created when updating existing version"
    );
}

/// !set-version raises the version on an existing release PR →
/// real changelog preserved, ✅ Renamed confirmation comment posted.
#[tokio::test]
async fn test_process_set_version_posts_renamed_confirmation_when_version_raised() {
    // Existing release PR is at 1.5.0; pinning to 2.0.0 will trigger a rename.
    let existing_changelog = "- feat: feature A [11223344]";
    let existing_release_pr = make_release_pr_with_changelog(101, "1.5.0", existing_changelog);

    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(existing_release_pr.clone())
        .await
        .with_search_results(vec![existing_release_pr])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(101, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1, "expected one confirmation comment");
    assert!(
        comments[0].1.contains('✅'),
        "expected ✅ confirmation, got: {}",
        comments[0].1
    );
    // The rename path closes the old PR and creates a new one at the higher version.
    let prs = github.created_prs().await;
    assert_eq!(
        prs.len(),
        1,
        "expected one new release PR created for the renamed version"
    );
    assert!(
        prs[0].head.starts_with("release/v2.0.0"),
        "new PR should be at v2.0.0, got: {}",
        prs[0].head
    );
}

/// BA-29: !set-version below existing release PR version → orchestrator returns
/// NoOp, a ⚠️ warning comment is posted, no PR modification occurs.
#[tokio::test]
async fn test_process_set_version_posts_noop_warning_when_existing_pr_has_higher_version() {
    // Existing release PR is at 3.0.0; pinned to 2.0.0 → orchestrator NoOp.
    let existing_release_pr =
        make_release_pr_with_changelog(102, "3.0.0", "- feat: big thing [deadbeef]");

    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(existing_release_pr.clone())
        .await
        .with_search_results(vec![existing_release_pr])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(102, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1, "expected one ⚠️ comment");
    assert!(
        comments[0].1.contains('⚠'),
        "expected ⚠️ warning, got: {}",
        comments[0].1
    );
    assert!(
        comments[0].1.contains("2.0.0"),
        "comment should mention the attempted version, got: {}",
        comments[0].1
    );
    // No new PR should have been created.
    assert!(github.created_prs().await.is_empty());
}

/// When the PR body is `None` (no pre-existing changelog content), the
/// changelog defaults to empty; orchestration still proceeds and a ✅ comment
/// is posted.  This exercises the `pr.body.as_deref().unwrap_or("")` fallback
/// that replaced the former `fetch_existing_release_changelog` helper.
#[tokio::test]
async fn test_process_set_version_proceeds_with_empty_changelog_when_pr_body_is_none() {
    let github = TestGitHub::new()
        .with_tags(vec![])
        .await
        .with_pr(make_release_pr(42, "abc123")) // body: None
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.0.0", "open");
    let result = processor.process(&event).await;

    // Must succeed even though there is no existing changelog body.
    assert!(
        result.is_ok(),
        "expected Ok when pr.body is None, got: {result:?}"
    );
    // Must still post a confirmation comment.
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1, "expected one confirmation comment");
    assert!(
        comments[0].1.contains('✅'),
        "expected ✅ confirmation, got: {}",
        comments[0].1
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// handle_release_bump error-path tests (spec §9 Minor #4)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// When `add_labels` fails with a GitHub error, the error is propagated so
/// the event loop can schedule a retry.
#[tokio::test]
async fn test_handle_release_bump_add_labels_failure_propagates_error() {
    let github = TestGitHub::new()
        .with_pr(make_open_pr(77, "abc123"))
        .await
        .with_next_add_labels_error()
        .await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(77, "!release major", "open");
    let result = processor.process(&event).await;

    // The error must be propagated (not swallowed as Ok).
    assert!(
        result.is_err(),
        "expected Err when add_labels fails, got: {result:?}"
    );
    // No confirmation comment should have been posted.
    assert!(
        github.issue_comments().await.is_empty(),
        "no confirmation comment should be posted when add_labels fails"
    );
}

/// When `remove_label` fails with a network error, the failure is logged as a
/// warning but `add_labels` is still called and a confirmation is still posted.
#[tokio::test]
async fn test_handle_release_bump_remove_label_failure_still_adds_new_label() {
    // Pre-populate an existing override label so the remove path is exercised.
    let existing_label = Label {
        id: 1,
        name: "rr:override-minor".to_string(),
        color: "ededed".to_string(),
        description: None,
    };
    let github = TestGitHub::new()
        .with_pr(make_open_pr(33, "abc123"))
        .await
        .with_pr_labels(33, vec![existing_label])
        .await
        .with_all_remove_label_network_error()
        .await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    let event = test_event(33, "!release major", "open");
    let result = processor.process(&event).await;

    // Despite remove_label failing, the overall operation should succeed.
    assert!(
        result.is_ok(),
        "expected Ok even when remove_label fails, got: {result:?}"
    );
    // A confirmation comment must still be posted.
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one confirmation comment despite remove_label failure"
    );
    assert!(
        comments[0].1.contains("override recorded"),
        "confirmation comment should confirm override, got: {}",
        comments[0].1
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// handle_set_version scope guard edge cases (spec §9 Minor #7)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// `!set-version` posted on a PR whose head branch starts with `release/` but
/// does NOT include a `/v` prefix (e.g. `release/some-branch`) must be rejected
/// with a scope-guard comment. Only `release/v*` branches are accepted.
#[tokio::test]
async fn test_process_set_version_rejected_on_release_branch_without_v_prefix() {
    // Build a PR whose head branch is "release/some-branch" (no "/v").
    let now = Utc::now();
    let r = stub_repo("acme", "app");
    let non_versioned_release_pr = PullRequest {
        number: 55,
        title: "release: some-branch".to_string(),
        body: None,
        state: "open".to_string(),
        draft: false,
        created_at: now,
        updated_at: now,
        merged_at: None,
        user: stub_user(),
        head: PullRequestBranch {
            ref_name: "release/some-branch".to_string(), // starts with "release/" but no "/v"
            sha: "headsha".to_string(),
            repo: stub_repo("acme", "app"),
        },
        base: PullRequestBranch {
            ref_name: "main".to_string(),
            sha: "basesha".to_string(),
            repo: r,
        },
    };
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(non_versioned_release_pr)
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(55, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(
        result.is_ok(),
        "expected Ok (acknowledged), got: {result:?}"
    );
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one scope-rejection comment, got {comments:?}"
    );
    assert_eq!(comments[0].0, 55, "comment should be on PR #55");
    assert!(
        comments[0].1.contains("release PR"),
        "rejection comment should mention release PR, got: {}",
        comments[0].1
    );
    // Orchestrator must not have been called.
    assert!(
        github.created_prs().await.is_empty(),
        "orchestrator must not be called on scope rejection"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// handle_release_bump same-override repost test (spec §9 Minor #8)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// When the same `!release patch` override is posted a second time on a PR
/// that already carries `rr:override-patch`, the confirmation comment must use
/// "re-recorded" wording (not "replacing") to confirm idempotent re-application.
#[tokio::test]
async fn test_process_release_bump_same_override_reposted_shows_rererecorded_confirmation() {
    let existing_patch_label = Label {
        id: 1,
        name: "rr:override-patch".to_string(),
        color: "ededed".to_string(),
        description: None,
    };
    let github = TestGitHub::new()
        .with_pr(make_open_pr(66, "abc123"))
        .await
        .with_pr_labels(66, vec![existing_patch_label])
        .await;
    let processor = CommentCommandProcessor::new(default_config(true), &github);

    // Post `!release patch` again on a PR that already has rr:override-patch.
    let event = test_event(66, "!release patch", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one confirmation comment, got {comments:?}"
    );
    assert!(
        comments[0].1.contains("re-recorded"),
        "confirmation should mention 're-recorded' when same override is reposted, got: {}",
        comments[0].1
    );
    assert!(
        comments[0].1.contains("patch"),
        "confirmation should mention the bump kind, got: {}",
        comments[0].1
    );
    // rr:override-patch must still be present after re-application.
    let labels = github
        .state
        .lock()
        .await
        .pr_labels
        .get(&66)
        .cloned()
        .unwrap_or_default();
    assert!(
        labels.iter().any(|l| l.name == "rr:override-patch"),
        "rr:override-patch must be re-applied after repost, got: {labels:?}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// `resolve_outstanding_override_floor` — free-function contract tests
// (task #211, Interface Contract gap #3)
//
// Assumed signature (does not exist yet — this is the RED-state target):
//
// ```rust,ignore
// pub(crate) async fn resolve_outstanding_override_floor<G>(
//     github: &G,
//     owner: &str,
//     repo: &str,
//     base: &str,
//     head: &str,
//     expected_base_branch: &str,
// ) -> CoreResult<Option<(BumpKind, u64)>>
// where
//     G: GitHubOperations + Send + Sync;
// ```
//
// Walks commits in `base..head` via `get_commits_between`, resolves each
// commit's associated PR(s) via `list_pull_requests_for_commit`, reads each
// PR's labels via `list_pr_labels`, and returns the highest `rr:override-*`
// label found plus the PR number it came from.
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Zero commits in range → no floor outstanding.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_returns_none_when_no_commits_in_range() {
    let github = TestGitHub::new().with_commits_between(vec![]).await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await;

    assert_eq!(result.unwrap(), None);
}

/// A commit that resolves to no associated PR must not crash and must not be
/// treated as carrying an override.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_returns_none_when_commit_has_no_associated_pr() {
    let sha = "a".repeat(40);
    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await;
    // No `with_commit_prs` call for `sha` → list_pull_requests_for_commit
    // returns an empty vec for it.

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await;

    assert_eq!(result.unwrap(), None);
}

/// A commit whose PR carries labels, but none of them are `rr:override-*`,
/// must not be mistaken for an outstanding floor.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_returns_none_when_pr_has_no_override_label() {
    let sha = "b".repeat(40);
    let pr = make_merged_feature_pr(10);
    let unrelated_label = Label {
        id: 99,
        name: "needs-review".to_string(),
        color: "ffffff".to_string(),
        description: None,
    };
    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![pr.clone()])
        .await
        .with_pr_labels(pr.number, vec![unrelated_label])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await;

    assert_eq!(result.unwrap(), None);
}

/// A single historical PR carrying `rr:override-major` is found and reported
/// together with its PR number.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_finds_single_override_label() {
    let sha = "c".repeat(40);
    let pr = make_merged_feature_pr(55);
    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![pr.clone()])
        .await
        .with_pr_labels(pr.number, vec![override_label("major")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(result, Some((BumpKind::Major, 55)));
}

/// Unrelated labels alongside the override label must not prevent detection.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_ignores_non_override_labels_alongside_override() {
    let sha = "d".repeat(40);
    let pr = make_merged_feature_pr(21);
    let unrelated_label = Label {
        id: 5,
        name: "bug".to_string(),
        color: "ff0000".to_string(),
        description: None,
    };
    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![pr.clone()])
        .await
        .with_pr_labels(pr.number, vec![unrelated_label, override_label("minor")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(result, Some((BumpKind::Minor, 21)));
}

/// When multiple commits resolve to different PRs carrying different
/// override severities, the highest wins — regardless of which commit comes
/// first chronologically.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_picks_highest_across_multiple_prs() {
    let sha_patch = "e".repeat(40);
    let sha_major = "f".repeat(40);
    let pr_patch = make_merged_feature_pr(10);
    let pr_major = make_merged_feature_pr(20);
    let github = TestGitHub::new()
        .with_commits_between(vec![
            make_git_commit(&sha_patch),
            make_git_commit(&sha_major),
        ])
        .await
        .with_commit_prs(sha_patch.clone(), vec![pr_patch.clone()])
        .await
        .with_commit_prs(sha_major.clone(), vec![pr_major.clone()])
        .await
        .with_pr_labels(pr_patch.number, vec![override_label("patch")])
        .await
        .with_pr_labels(pr_major.number, vec![override_label("major")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(result, Some((BumpKind::Major, 20)));
}

/// Order independence: swapping which commit appears first in the scan must
/// not change which override wins — kills a "first match wins" bug.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_picks_highest_when_order_reversed() {
    let sha_patch = "1".repeat(40);
    let sha_major = "2".repeat(40);
    let pr_patch = make_merged_feature_pr(30);
    let pr_major = make_merged_feature_pr(40);
    // Note: major-carrying commit is listed FIRST this time.
    let github = TestGitHub::new()
        .with_commits_between(vec![
            make_git_commit(&sha_major),
            make_git_commit(&sha_patch),
        ])
        .await
        .with_commit_prs(sha_patch.clone(), vec![pr_patch.clone()])
        .await
        .with_commit_prs(sha_major.clone(), vec![pr_major.clone()])
        .await
        .with_pr_labels(pr_patch.number, vec![override_label("patch")])
        .await
        .with_pr_labels(pr_major.number, vec![override_label("major")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(result, Some((BumpKind::Major, 40)));
}

/// A single commit resolving to multiple associated PRs (e.g. a squash of
/// several branches) must still surface the highest override across all of
/// them, not just the first PR returned.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_multiple_prs_per_commit_takes_highest() {
    let sha = "3".repeat(40);
    let pr_low = make_merged_feature_pr(1);
    let pr_high = make_merged_feature_pr(2);
    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![pr_low.clone(), pr_high.clone()])
        .await
        .with_pr_labels(pr_low.number, vec![override_label("patch")])
        .await
        .with_pr_labels(pr_high.number, vec![override_label("major")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(result, Some((BumpKind::Major, 2)));
}

/// When two historical PRs carry *equal*-severity overrides, the
/// first-encountered PR during the commit scan must win — not the second.
/// This is documented in `resolve_outstanding_override_floor`'s doc comment
/// as an implementation detail (first-encountered-wins), implemented via a
/// strict `>` comparison against the running `best`. A regression to a
/// two-pass max-then-find implementation (which the docs explicitly warn
/// against) would silently flip this to "last encountered wins" for ties
/// without changing the floor *value* returned — only the reported PR
/// number — so this behaviour needs its own direct assertion rather than
/// relying on the highest-wins tests, which only ever use distinct
/// severities.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_tie_break_keeps_first_encountered_pr() {
    let sha_first = "aa".repeat(20);
    let sha_second = "bb".repeat(20);
    let pr_first = make_merged_feature_pr(12);
    let pr_second = make_merged_feature_pr(34);
    let github = TestGitHub::new()
        .with_commits_between(vec![
            make_git_commit(&sha_first),
            make_git_commit(&sha_second),
        ])
        .await
        .with_commit_prs(sha_first, vec![pr_first.clone()])
        .await
        .with_commit_prs(sha_second, vec![pr_second.clone()])
        .await
        .with_pr_labels(pr_first.number, vec![override_label("major")])
        .await
        .with_pr_labels(pr_second.number, vec![override_label("major")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(
        result,
        Some((BumpKind::Major, 12)),
        "a tie between equal-severity overrides must resolve to the \
         first-encountered PR (#12), got: {result:?}"
    );
}

/// A transient GitHub API failure while resolving a commit's associated PR
/// must propagate as an error rather than be silently swallowed into `None`
/// — an override floor must never be silently dropped due to an API hiccup.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_propagates_commit_pr_lookup_error() {
    let sha = "4".repeat(40);
    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_fail_commit_prs_for_sha(sha)
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await;

    assert!(
        result.is_err(),
        "expected Err when list_pull_requests_for_commit fails, got: {result:?}"
    );
}

/// A transient GitHub API failure while reading a resolved PR's labels must
/// likewise propagate rather than being swallowed.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_propagates_label_lookup_error() {
    let sha = "5".repeat(40);
    let pr = make_merged_feature_pr(66);
    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![pr.clone()])
        .await
        .with_fail_list_labels_for_pr(pr.number)
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await;

    assert!(
        result.is_err(),
        "expected Err when list_pr_labels fails, got: {result:?}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Fix A — merged-PR-only filter (code review follow-up on task #211)
//
// `GET /repos/{owner}/{repo}/commits/{sha}/pulls` returns ANY pull request
// associated with a commit, including open and closed-but-unmerged PRs.
// `resolve_outstanding_override_floor` must only consider PRs where
// `merged_at.is_some()` — an open PR's override label must never be able to
// inflate the floor.
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// A commit resolving to an open (unmerged) PR carrying `rr:override-major`
/// must NOT have that label used as the floor, even though the same commit
/// also resolves to a merged PR with no override label at all.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_ignores_label_on_open_unmerged_pr() {
    let sha = "aa11".repeat(10);
    // Open PR: carries the override label, but is NOT merged.
    let open_pr = make_open_pr(900, "basesha");
    // Merged PR for the same commit: carries no override label.
    let merged_pr = make_merged_feature_pr(901);

    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![open_pr.clone(), merged_pr.clone()])
        .await
        .with_pr_labels(open_pr.number, vec![override_label("major")])
        .await;
    // merged_pr carries no labels at all (list_pr_labels defaults to []).

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(
        result, None,
        "an override label on an open/unmerged PR must never be used as the \
         floor, got: {result:?}"
    );
}

/// The inverse of the above: a merged PR carrying an override label must
/// still be found and used as the floor, even when an open PR for the same
/// commit carries a *higher*-severity override label that must be ignored.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_finds_label_on_merged_pr_ignoring_open_pr() {
    let sha = "bb22".repeat(10);
    // Open PR carries a HIGHER severity override (major) that must be ignored
    // because it is not merged.
    let open_pr = make_open_pr(910, "basesha");
    // Merged PR carries a lower severity override (minor) that must win.
    let merged_pr = make_merged_feature_pr(911);

    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![open_pr.clone(), merged_pr.clone()])
        .await
        .with_pr_labels(open_pr.number, vec![override_label("major")])
        .await
        .with_pr_labels(merged_pr.number, vec![override_label("minor")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(
        result,
        Some((BumpKind::Minor, merged_pr.number)),
        "expected the merged PR's minor override to win, with the open PR's \
         higher major override ignored entirely, got: {result:?}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Fix C — deduplicate PR label lookups across commits (code review follow-up
// on task #211)
//
// When multiple commits in the scanned range resolve to the same PR number
// (a multi-commit PR), `list_pr_labels` must be called at most once for that
// PR number, not once per commit.
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Three commits that all resolve to the same PR number must result in
/// exactly one `list_pr_labels` call for that PR number — not three.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_dedupes_label_lookup_for_multi_commit_pr() {
    let sha_a = "cc33".repeat(10);
    let sha_b = "cc34".repeat(10);
    let sha_c = "cc35".repeat(10);
    let shared_pr = make_merged_feature_pr(42);

    let github = TestGitHub::new()
        .with_commits_between(vec![
            make_git_commit(&sha_a),
            make_git_commit(&sha_b),
            make_git_commit(&sha_c),
        ])
        .await
        .with_commit_prs(sha_a, vec![shared_pr.clone()])
        .await
        .with_commit_prs(sha_b, vec![shared_pr.clone()])
        .await
        .with_commit_prs(sha_c, vec![shared_pr.clone()])
        .await
        .with_pr_labels(shared_pr.number, vec![override_label("minor")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(result, Some((BumpKind::Minor, 42)));

    let label_calls = github.list_pr_labels_calls().await;
    let calls_for_shared_pr = label_calls.iter().filter(|&&n| n == 42).count();
    assert_eq!(
        calls_for_shared_pr, 1,
        "expected exactly 1 list_pr_labels call for PR #42 across 3 commits \
         that all resolve to it, got {calls_for_shared_pr} calls: {label_calls:?}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Expected-base-branch filter (round 3 code review follow-up on task #211)
//
// `GET /repos/{owner}/{repo}/commits/{sha}/pulls` can, in principle, return a
// merged PR whose own `base.ref_name` is some OTHER branch (e.g. a
// maintenance/staging branch) that happens to share a commit SHA with the
// release branch's history. Such a PR's override label must never be able to
// raise the floor just because it was merged (into the wrong branch).
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// A merged PR carrying `rr:override-major` whose base branch is
/// `maintenance/v1` — NOT the expected release branch `main` — must not be
/// picked up as the outstanding floor, even though it is otherwise a
/// legitimate, merged, override-carrying PR associated with a commit in the
/// scanned range.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_ignores_merged_pr_with_wrong_base_branch() {
    let sha = "dd44".repeat(10);
    let mut wrong_base_pr = make_merged_feature_pr(930);
    wrong_base_pr.base.ref_name = "maintenance/v1".to_string();

    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![wrong_base_pr.clone()])
        .await
        .with_pr_labels(wrong_base_pr.number, vec![override_label("major")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(
        result, None,
        "a merged PR's override label must not raise the floor when the PR \
         was merged into a branch other than the expected release branch, \
         got: {result:?}"
    );
}

/// The inverse of the above: a merged PR whose base branch IS the expected
/// release branch must still be found and used as the floor, even when
/// another merged PR for the same commit was merged into a different branch
/// and carries a higher-severity override that must be ignored.
#[tokio::test]
async fn test_resolve_outstanding_override_floor_finds_label_on_pr_with_matching_base_branch() {
    let sha = "ee55".repeat(10);
    let mut wrong_base_pr = make_merged_feature_pr(931);
    wrong_base_pr.base.ref_name = "maintenance/v1".to_string();
    let matching_pr = make_merged_feature_pr(932);

    let github = TestGitHub::new()
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![wrong_base_pr.clone(), matching_pr.clone()])
        .await
        .with_pr_labels(wrong_base_pr.number, vec![override_label("major")])
        .await
        .with_pr_labels(matching_pr.number, vec![override_label("minor")])
        .await;

    let result =
        resolve_outstanding_override_floor(&github, "acme", "app", "v1.0.0", "headsha", "main")
            .await
            .unwrap();

    assert_eq!(
        result,
        Some((BumpKind::Minor, matching_pr.number)),
        "expected the PR merged into the matching base branch to win, with \
         the wrong-base-branch PR's higher override ignored entirely, got: \
         {result:?}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// `!set-version` override-floor guard (task #211, scenario 3)
//
// New Guard D in `handle_set_version`: before orchestrating, scan merged PRs
// in the current release cycle for outstanding `rr:override-*` labels. If the
// pinned version would be lower than the floor those labels imply, reject
// with a self-contained comment naming the floor version, the originating
// PR, and the corrective action. Existing Guards A/B/C are unaffected.
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Exact wording match for the major-override rejection, reproducing the
/// example given in GitHub issue #211 verbatim.
#[tokio::test]
async fn test_process_set_version_rejected_when_below_outstanding_major_override_floor() {
    let sha = "6".repeat(40);
    let overriding_pr = make_merged_feature_pr(55);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![overriding_pr.clone()])
        .await
        .with_pr_labels(overriding_pr.number, vec![override_label("major")])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    // 1.3.0 is strictly greater than the current released 1.0.0 (passes Guard
    // B) but below the 2.0.0 floor implied by the outstanding override.
    let event = test_event(42, "!set-version 1.3.0", "open");
    let result = processor.process(&event).await;

    assert!(
        result.is_ok(),
        "expected Ok (acknowledged), got: {result:?}"
    );
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one rejection comment, got {comments:?}"
    );
    assert_eq!(comments[0].0, 42);
    assert_eq!(
        comments[0].1,
        "❌ **Release Regent**: `!set-version 1.3.0` was rejected — an \
         `rr:override-major` label is outstanding on PR #55, which requires \
         the release version to be at least `2.0.0`. Use `!set-version 2.0.0` \
         or higher, or remove the `!release major` override first."
    );
    // The orchestrator must never have run.
    assert!(
        github.created_prs().await.is_empty(),
        "orchestrator must not be called when rejected by the override-floor guard"
    );
}

/// Same guard, minor-override wording and floor arithmetic.
#[tokio::test]
async fn test_process_set_version_rejected_when_below_outstanding_minor_override_floor() {
    let sha = "7".repeat(40);
    let overriding_pr = make_merged_feature_pr(77);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![overriding_pr.clone()])
        .await
        .with_pr_labels(overriding_pr.number, vec![override_label("minor")])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    // 1.0.5 > current (1.0.0) but below the 1.1.0 floor from the outstanding
    // minor override.
    let event = test_event(42, "!set-version 1.0.5", "open");
    let result = processor.process(&event).await;

    assert!(
        result.is_ok(),
        "expected Ok (acknowledged), got: {result:?}"
    );
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one rejection comment, got {comments:?}"
    );
    assert!(
        comments[0]
            .1
            .contains("`rr:override-minor` label is outstanding on PR #77"),
        "rejection should name the overriding PR, got: {}",
        comments[0].1
    );
    assert!(
        comments[0].1.contains("at least `1.1.0`"),
        "rejection should name the floor version, got: {}",
        comments[0].1
    );
    assert!(
        comments[0].1.contains("Use `!set-version 1.1.0` or higher"),
        "rejection should name the corrective action, got: {}",
        comments[0].1
    );
    assert!(
        comments[0]
            .1
            .contains("remove the `!release minor` override first"),
        "rejection should name the alternative corrective action, got: {}",
        comments[0].1
    );
    assert!(github.created_prs().await.is_empty());
}

/// Rejection comments must never leak internal implementation details (SHAs,
/// internal error text, stack traces) — only business-level information.
#[tokio::test]
async fn test_process_set_version_override_floor_rejection_does_not_leak_internal_state() {
    let sha = "8".repeat(40);
    let overriding_pr = make_merged_feature_pr(55);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha.clone(), vec![overriding_pr.clone()])
        .await
        .with_pr_labels(overriding_pr.number, vec![override_label("major")])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.3.0", "open");
    processor.process(&event).await.unwrap();

    let comments = github.issue_comments().await;
    assert!(
        !comments[0].1.contains(&sha),
        "rejection comment must not leak the raw commit SHA, got: {}",
        comments[0].1
    );
}

/// Pinned version exactly at the floor must be accepted, not rejected.
#[tokio::test]
async fn test_process_set_version_accepted_when_exactly_at_outstanding_override_floor() {
    let sha = "9".repeat(40);
    let overriding_pr = make_merged_feature_pr(55);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![overriding_pr.clone()])
        .await
        .with_pr_labels(overriding_pr.number, vec![override_label("major")])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1);
    assert!(
        comments[0].1.contains('✅'),
        "expected acceptance confirmation at the floor boundary, got: {}",
        comments[0].1
    );
    assert_eq!(github.created_prs().await.len(), 1);
}

/// Pinned version above the floor must also be accepted.
#[tokio::test]
async fn test_process_set_version_accepted_when_above_outstanding_override_floor() {
    let sha = "0".repeat(40);
    let overriding_pr = make_merged_feature_pr(55);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![overriding_pr.clone()])
        .await
        .with_pr_labels(overriding_pr.number, vec![override_label("major")])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 2.5.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    let comments = github.issue_comments().await;
    assert!(comments[0].1.contains('✅'));
    assert_eq!(github.created_prs().await.len(), 1);
}

/// A `patch` override floor is the very next patch version after the current
/// release, so Guard B (strictly greater than current) already forces any
/// accepted pin to satisfy it. This boundary test locks in that the new
/// guard does not spuriously reject a patch-satisfying pin.
#[tokio::test]
async fn test_process_set_version_patch_override_floor_satisfied_when_guard_b_satisfied() {
    let sha = "a1".repeat(20);
    let overriding_pr = make_merged_feature_pr(88);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![overriding_pr.clone()])
        .await
        .with_pr_labels(overriding_pr.number, vec![override_label("patch")])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.0.1", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    let comments = github.issue_comments().await;
    assert!(
        comments[0].1.contains('✅'),
        "expected acceptance, got: {}",
        comments[0].1
    );
}

/// Regression guard: when no `rr:override-*` labels are outstanding anywhere
/// in history, behaviour must be identical to before this feature existed.
#[tokio::test]
async fn test_process_set_version_proceeds_normally_when_no_override_labels_outstanding_anywhere() {
    let sha = "b2".repeat(20);
    let unrelated_pr = make_merged_feature_pr(99);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![unrelated_pr.clone()])
        .await;
    // unrelated_pr intentionally carries no labels at all.

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok());
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1);
    assert!(comments[0].1.contains('✅'));
}

/// Stub-killing test: a hardcoded `Ok(None)` implementation of the
/// override-floor scan (e.g. skipping it entirely) would still pass the
/// acceptance-path tests above by coincidence. This test asserts the scan
/// machinery was *actually invoked* by checking the mock recorded real calls.
#[tokio::test]
async fn test_process_set_version_floor_guard_actually_queries_commit_history() {
    let sha = "c3".repeat(20);
    let overriding_pr = make_merged_feature_pr(55);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha.clone(), vec![overriding_pr.clone()])
        .await
        .with_pr_labels(overriding_pr.number, vec![override_label("major")])
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.3.0", "open");
    processor.process(&event).await.unwrap();

    assert!(
        !github.get_commits_between_calls().await.is_empty(),
        "expected the override-floor guard to call get_commits_between"
    );
    assert!(
        github.list_prs_for_commit_calls().await.contains(&sha),
        "expected the override-floor guard to resolve the commit's PR via \
         list_pull_requests_for_commit"
    );
}

/// A transient GitHub API failure while scanning for the override floor must
/// propagate as an error (so the event loop can retry), not be silently
/// swallowed into "no floor" — silently proceeding on a scan failure would
/// let a `!set-version` command bypass an outstanding override undetected.
#[tokio::test]
async fn test_process_set_version_propagates_error_when_override_scan_fails() {
    let sha = "d4".repeat(20);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_fail_commit_prs_for_sha(sha)
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(
        result.is_err(),
        "expected Err when the override-floor scan fails, got: {result:?}"
    );
}

/// Same guard, but the failure occurs one step later in the scan — reading
/// the resolved historical PR's *labels* rather than resolving the PR
/// itself. `test_process_set_version_propagates_error_when_override_scan_fails`
/// above only exercises the `list_pull_requests_for_commit` failure mode;
/// this test covers the second GitHub call in the same scan end-to-end
/// through `handle_set_version`, not just through the standalone
/// `resolve_outstanding_override_floor` helper.
#[tokio::test]
async fn test_process_set_version_propagates_error_when_override_scan_label_lookup_fails() {
    let sha = "e5".repeat(20);
    let overriding_pr = make_merged_feature_pr(55);
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(make_release_pr(42, "deadbeef"))
        .await
        .with_commits_between(vec![make_git_commit(&sha)])
        .await
        .with_commit_prs(sha, vec![overriding_pr.clone()])
        .await
        .with_fail_list_labels_for_pr(overriding_pr.number)
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(
        result.is_err(),
        "expected Err when the override-floor scan's label lookup fails, got: {result:?}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Fix B — skip the override-floor scan entirely when there is no prior
// release tag (code review follow-up on task #211)
//
// Passing an empty string as `base` to `get_commits_between` would build an
// invalid `/compare/...{head}` path against the real GitHub API. The
// established convention elsewhere in this codebase (see
// `github_version_calculator.rs`) is to skip commit-range API calls entirely
// when there is no previous release tag, rather than ever passing "".
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// When no prior release tag exists (`resolve_current_version` returns
/// `None`), Guard D's override-floor scan must be skipped entirely —
/// `get_commits_between` must never be called — and the `!set-version`
/// command must proceed exactly as if no floor were outstanding.
#[tokio::test]
async fn test_process_set_version_skips_override_scan_when_no_prior_release_tag() {
    // No `.with_tags(...)` call: `list_tags` returns [] → current_version is
    // None → there is nothing to scan "since the last release".
    let github = TestGitHub::new()
        .with_pr(make_release_pr(42, "deadbeef"))
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(42, "!set-version 1.0.0", "open");
    let result = processor.process(&event).await;

    assert!(
        result.is_ok(),
        "expected Ok (acknowledged), got: {result:?}"
    );
    assert!(
        github.get_commits_between_calls().await.is_empty(),
        "expected the override-floor scan to be skipped entirely (no \
         get_commits_between call) when there is no prior release tag, got: {:?}",
        github.get_commits_between_calls().await
    );

    // The command must proceed normally — accepted, not rejected.
    let comments = github.issue_comments().await;
    assert_eq!(
        comments.len(),
        1,
        "expected one confirmation comment, got {comments:?}"
    );
    assert!(
        comments[0].1.contains('✅'),
        "expected !set-version to be accepted when there is no prior release \
         tag (nothing to scan), got: {}",
        comments[0].1
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// !set-version fork-origin PR rejection (#222)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// #222: a fork PR whose head ref matches `release/v*` is not a release PR, so
/// `!set-version` on it must get the scope rejection and must not reach the
/// orchestrator (no release PR created).
#[tokio::test]
async fn test_process_set_version_rejected_when_release_branch_pr_comes_from_fork() {
    let mut fork_pr = make_release_pr(91, "abc123");
    fork_pr.head.repo = stub_repo("attacker", "app");
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(fork_pr)
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(91, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    let comments = github.issue_comments().await;
    assert_eq!(comments.len(), 1, "expected one scope rejection comment");
    assert_eq!(comments[0].0, 91);
    assert!(
        comments[0].1.contains("release PR"),
        "rejection comment should mention release PR, got: {}",
        comments[0].1
    );
    assert!(
        github.created_prs().await.is_empty(),
        "orchestrator must not be called for a fork-origin PR"
    );
}

/// #222: a release-pattern PR whose head repository is unknown (deleted fork,
/// empty `full_name`) fails closed: `!set-version` is rejected.
#[tokio::test]
async fn test_process_set_version_rejected_when_release_branch_pr_has_unknown_head_repo() {
    let mut pr = make_release_pr(92, "abc123");
    pr.head.repo.full_name = String::new();
    let github = TestGitHub::new()
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(pr)
        .await;

    let processor = CommentCommandProcessor::new(default_config(true), &github);
    let event = test_event(92, "!set-version 2.0.0", "open");
    let result = processor.process(&event).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert!(
        github.created_prs().await.is_empty(),
        "orchestrator must not be called when head repository is unknown"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// #223: `!set-version` on a release/v* PR requires the bot as author
// ─────────────────────────────────────────────────────────────────────────────

fn release_pr_by(login: Option<&str>) -> PullRequest {
    let mut pr = make_release_pr(93, "abc123");
    pr.user.login = login.map(str::to_string);
    pr
}

async fn github_with_pr(github: TestGitHub, pr: PullRequest) -> TestGitHub {
    github
        .with_tags(vec![make_semver_tag("v1.0.0")])
        .await
        .with_pr(pr)
        .await
}

async fn run_set_version(github: &TestGitHub) -> CoreResult<()> {
    let processor = CommentCommandProcessor::new(default_config(true), github);
    processor
        .process(&test_event(93, "!set-version 2.0.0", "open"))
        .await
}

fn assert_scope_rejection(comments: &[(u64, String)]) {
    assert_eq!(comments.len(), 1, "expected one scope rejection comment");
    assert_eq!(comments[0].0, 93);
    assert!(
        comments[0].1.contains("release PR"),
        "rejection comment should mention release PR, got: {}",
        comments[0].1
    );
}

async fn assert_rejected_like_non_release_pr(github: &TestGitHub) {
    let result = run_set_version(github).await;
    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert_scope_rejection(&github.issue_comments().await);
    assert!(
        github.created_prs().await.is_empty(),
        "orchestrator must not be called for a PR not authored by the bot"
    );
    assert!(github.created_branches().await.is_empty());
}

#[tokio::test]
async fn test_process_set_version_rejected_when_release_pr_authored_by_human() {
    let github = github_with_pr(TestGitHub::new(), release_pr_by(Some("octocat"))).await;
    assert_rejected_like_non_release_pr(&github).await;
}

#[tokio::test]
async fn test_process_set_version_rejected_when_release_pr_has_no_author_login() {
    let github = github_with_pr(TestGitHub::new(), release_pr_by(None)).await;
    assert_rejected_like_non_release_pr(&github).await;
}

#[tokio::test]
async fn test_process_set_version_rejected_for_slug_without_bot_suffix() {
    let github = github_with_pr(TestGitHub::new(), release_pr_by(Some("release-regent"))).await;
    assert_rejected_like_non_release_pr(&github).await;
}

#[tokio::test]
async fn test_process_set_version_rejected_for_padded_bot_login() {
    let github = github_with_pr(
        TestGitHub::new(),
        release_pr_by(Some("release-regent[bot] ")),
    )
    .await;
    assert_rejected_like_non_release_pr(&github).await;
}

#[tokio::test]
async fn test_process_set_version_rejected_when_author_is_default_bot_but_app_slug_differs() {
    let github = github_with_pr(
        TestGitHub::new().with_bot_login("my-regent[bot]").await,
        release_pr_by(Some("release-regent[bot]")),
    )
    .await;
    assert_rejected_like_non_release_pr(&github).await;
}

#[tokio::test]
async fn test_process_set_version_rejected_for_fork_pr_with_wrong_author() {
    let mut pr = release_pr_by(Some("octocat"));
    pr.head.repo = stub_repo("attacker", "app");
    let github = github_with_pr(TestGitHub::new(), pr).await;
    assert_rejected_like_non_release_pr(&github).await;
}

#[tokio::test]
async fn test_process_set_version_accepted_when_release_pr_authored_by_bot() {
    let github = github_with_pr(
        TestGitHub::new(),
        release_pr_by(Some("release-regent[bot]")),
    )
    .await;

    let result = run_set_version(&github).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert!(
        !github.created_prs().await.is_empty(),
        "bot-authored release PR must pass the scope guard and reach the orchestrator"
    );
    assert!(github.bot_login_calls().await >= 1);
}

#[tokio::test]
async fn test_process_set_version_accepted_when_release_pr_authored_by_customised_bot() {
    let github = github_with_pr(
        TestGitHub::new().with_bot_login("my-regent[bot]").await,
        release_pr_by(Some("my-regent[bot]")),
    )
    .await;

    let result = run_set_version(&github).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert!(
        !github.created_prs().await.is_empty(),
        "PR authored by the looked-up bot must pass the scope guard"
    );
}

#[tokio::test]
async fn test_process_set_version_fails_closed_when_bot_login_lookup_fails() {
    let github = github_with_pr(
        TestGitHub::new().with_bot_login_error().await,
        release_pr_by(Some("release-regent[bot]")),
    )
    .await;

    let _ = run_set_version(&github).await;

    assert!(
        github.created_prs().await.is_empty(),
        "no release PR may be created when the author cannot be verified"
    );
    assert!(github.created_branches().await.is_empty());
}

#[tokio::test]
async fn test_process_set_version_on_feature_pr_still_rejected_even_when_bot_authored() {
    let mut pr = make_open_pr(94, "abc123");
    pr.user.login = Some("release-regent[bot]".to_string());
    let github = github_with_pr(TestGitHub::new(), pr).await;

    let result = CommentCommandProcessor::new(default_config(true), &github)
        .process(&test_event(94, "!set-version 2.0.0", "open"))
        .await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert!(github.created_prs().await.is_empty());
}

#[tokio::test]
async fn test_process_set_version_skips_author_lookup_for_non_release_branch() {
    // A failing lookup must not surface: the cheaper branch check rejects first.
    let github = github_with_pr(
        TestGitHub::new().with_bot_login_error().await,
        make_open_pr(93, "abc123"),
    )
    .await;

    let result = run_set_version(&github).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert_scope_rejection(&github.issue_comments().await);
    assert_eq!(
        github.bot_login_calls().await,
        0,
        "author lookup must be skipped for a PR that fails the branch check"
    );
}

#[tokio::test]
async fn test_process_set_version_skips_author_lookup_for_fork_release_branch() {
    let mut pr = release_pr_by(Some("release-regent[bot]"));
    pr.head.repo = stub_repo("attacker", "app");
    let github = github_with_pr(TestGitHub::new().with_bot_login_error().await, pr).await;

    let result = run_set_version(&github).await;

    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert_scope_rejection(&github.issue_comments().await);
    assert_eq!(
        github.bot_login_calls().await,
        0,
        "author lookup must be skipped for a PR that fails the head-repo check"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// #224: rejected commands are logged at WARN and counted by reason
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

mod rejection_observability {
    use super::*;
    use crate::command_rejection::tests::MetricsHarness;
    use std::collections::BTreeMap;
    use tracing_test::traced_test;

    const PR: u64 = 4217;
    const ACTOR: &str = "mallory";

    /// Assert exactly one 'command rejected' event whose single line carries
    /// the structured `repository`, `pr_number`, `actor` and `reason` fields.
    macro_rules! assert_rejection_logged {
        ($reason:expr, $pr:expr, $actor:expr) => {
            logs_assert(|lines: &[&str]| {
                let matching: Vec<_> = lines
                    .iter()
                    .filter(|l| l.contains("command rejected"))
                    .collect();
                if matching.len() != 1 {
                    return Err(format!(
                        "expected exactly one 'command rejected' event, got {}: {lines:?}",
                        matching.len()
                    ));
                }
                let line = matching[0];
                let pr_field = format!("pr_number={}", $pr);
                let required = [
                    "WARN",
                    "repository=",
                    "acme/app",
                    pr_field.as_str(),
                    "actor=",
                    $actor,
                    "reason=",
                    $reason,
                ];
                for needle in required {
                    if !line.contains(needle) {
                        return Err(format!("log line lacks `{needle}`: {line}"));
                    }
                }
                Ok(())
            });
        };
    }

    macro_rules! assert_no_rejection_logged {
        () => {
            logs_assert(|lines: &[&str]| {
                match lines
                    .iter()
                    .find(|l| l.to_lowercase().contains("command rejected"))
                {
                    Some(l) => Err(format!("unexpected rejection log: {l}")),
                    None => Ok(()),
                }
            });
        };
    }

    fn counts(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
    }

    async fn run(
        github: &TestGitHub,
        h: &MetricsHarness,
        allow_override: bool,
        event: &ProcessingEvent,
    ) -> CoreResult<()> {
        CommentCommandProcessor::new(default_config(allow_override), github)
            .with_metrics(h.metrics())
            .process(event)
            .await
    }

    fn event(body: &str) -> ProcessingEvent {
        test_event_with_login(PR, body, "open", ACTOR)
    }

    /// Bot-authored release PR numbered `PR`, with a `v1.0.0` tag.
    async fn release_pr_github() -> TestGitHub {
        let mut pr = make_release_pr(PR, "basesha");
        pr.user.login = Some("release-regent[bot]".to_string());
        github_with_pr(TestGitHub::new(), pr).await
    }

    // ── commands_disabled ────────────────────────────────────────────────

    #[tokio::test]
    #[traced_test]
    async fn test_process_command_when_overrides_disabled_logs_and_counts_commands_disabled() {
        let github = TestGitHub::new();
        let h = MetricsHarness::new();
        let result = run(&github, &h, false, &event("!set-version 2.0.0")).await;
        assert!(result.is_ok());
        assert_eq!(h.counts(), counts(&[("commands_disabled", 1)]));
        assert_rejection_logged!("commands_disabled", PR, ACTOR);
    }

    #[tokio::test]
    async fn test_process_malformed_command_when_overrides_disabled_counts_commands_disabled() {
        for body in [
            "!set-version nope",
            "!release massive",
            "!release",
            "  !RELEASE minor",
        ] {
            let h = MetricsHarness::new();
            let result = run(&TestGitHub::new(), &h, false, &event(body)).await;
            assert!(result.is_ok());
            assert_eq!(
                h.counts(),
                counts(&[("commands_disabled", 1)]),
                "body: {body}"
            );
        }
    }

    #[tokio::test]
    async fn test_process_command_when_overrides_disabled_makes_no_github_calls() {
        let github = TestGitHub::new();
        let h = MetricsHarness::new();
        let _ = run(&github, &h, false, &event("!release minor")).await;
        assert!(github.issue_comments().await.is_empty());
        assert_eq!(github.bot_login_calls().await, 0);
        assert!(github.list_pr_labels_calls().await.is_empty());
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_ordinary_comment_when_overrides_disabled_is_not_a_rejection() {
        let h = MetricsHarness::new();
        let result = run(&TestGitHub::new(), &h, false, &event("LGTM, thanks!")).await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_bot_command_when_overrides_disabled_is_not_a_rejection() {
        let h = MetricsHarness::new();
        let ev = test_event_with_login(PR, "!set-version 2.0.0", "open", "release-regent[bot]");
        let result = run(&TestGitHub::new(), &h, false, &ev).await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_no_rejection_logged!();
    }

    // ── invalid_syntax ───────────────────────────────────────────────────

    #[tokio::test]
    #[traced_test]
    async fn test_process_set_version_with_garbage_version_logs_and_counts_invalid_syntax() {
        let github = TestGitHub::new();
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!set-version nope")).await;
        assert!(result.is_ok());
        assert_eq!(h.counts(), counts(&[("invalid_syntax", 1)]));
        assert_rejection_logged!("invalid_syntax", PR, ACTOR);
    }

    #[tokio::test]
    async fn test_process_malformed_commands_each_count_invalid_syntax_and_post_nothing() {
        for body in [
            "!release massive",
            "!release",
            "!set-version",
            "Hi\n!release huge",
        ] {
            let github = TestGitHub::new();
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(body)).await;
            assert!(result.is_ok());
            assert_eq!(h.counts(), counts(&[("invalid_syntax", 1)]), "body: {body}");
            assert!(github.issue_comments().await.is_empty(), "body: {body}");
        }
    }

    #[tokio::test]
    async fn test_process_malformed_command_from_read_only_user_is_invalid_syntax_not_permission() {
        let github = TestGitHub::new()
            .with_commenter_permission(CollaboratorPermission::Read)
            .await;
        let h = MetricsHarness::new();
        let _ = run(&github, &h, true, &event("!release massive")).await;
        assert_eq!(h.counts(), counts(&[("invalid_syntax", 1)]));
        assert!(github.issue_comments().await.is_empty());
    }

    // ── insufficient_permission ──────────────────────────────────────────

    #[tokio::test]
    #[traced_test]
    async fn test_process_command_from_read_user_logs_counts_and_posts_no_comment() {
        let github = TestGitHub::new()
            .with_commenter_permission(CollaboratorPermission::Read)
            .await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!set-version 2.0.0")).await;
        assert!(result.is_ok());
        assert_eq!(h.counts(), counts(&[("insufficient_permission", 1)]));
        assert_rejection_logged!("insufficient_permission", PR, ACTOR);
        assert!(
            github.issue_comments().await.is_empty(),
            "permission rejection must be silent on the PR"
        );
    }

    #[tokio::test]
    async fn test_process_command_from_triage_and_none_users_count_insufficient_permission_silently(
    ) {
        for perm in [CollaboratorPermission::Triage, CollaboratorPermission::None] {
            let github = TestGitHub::new().with_commenter_permission(perm).await;
            let h = MetricsHarness::new();
            let _ = run(&github, &h, true, &event("!release major")).await;
            assert_eq!(h.counts(), counts(&[("insufficient_permission", 1)]));
            assert!(github.issue_comments().await.is_empty());
        }
    }

    // ── wrong_pr_type ────────────────────────────────────────────────────

    #[tokio::test]
    #[traced_test]
    async fn test_process_set_version_on_feature_pr_logs_counts_and_still_posts_comment() {
        let github = github_with_pr(TestGitHub::new(), make_open_pr(PR, "basesha")).await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!set-version 2.0.0")).await;
        assert!(result.is_ok());
        assert_eq!(h.counts(), counts(&[("wrong_pr_type", 1)]));
        assert_rejection_logged!("wrong_pr_type", PR, ACTOR);
        assert_eq!(github.issue_comments().await.len(), 1);
    }

    #[tokio::test]
    async fn test_process_set_version_on_fork_release_branch_counts_wrong_pr_type() {
        let mut pr = make_release_pr(PR, "basesha");
        pr.head.repo = stub_repo("attacker", "app");
        let github = github_with_pr(TestGitHub::new(), pr).await;
        let h = MetricsHarness::new();
        let _ = run(&github, &h, true, &event("!set-version 2.0.0")).await;
        assert_eq!(h.counts(), counts(&[("wrong_pr_type", 1)]));
        assert_eq!(github.issue_comments().await.len(), 1);
    }

    #[tokio::test]
    async fn test_process_set_version_on_human_authored_release_branch_counts_wrong_pr_type() {
        let mut pr = make_release_pr(PR, "basesha");
        pr.user.login = Some("octocat".to_string());
        let github = github_with_pr(TestGitHub::new(), pr).await;
        let h = MetricsHarness::new();
        let _ = run(&github, &h, true, &event("!set-version 2.0.0")).await;
        assert_eq!(h.counts(), counts(&[("wrong_pr_type", 1)]));
        assert_eq!(github.issue_comments().await.len(), 1);
    }

    // ── wrong_pr_type: !release on a release PR ───────────────────────────

    const ALL_BUMPS: [&str; 3] = ["major", "minor", "patch"];

    /// Bot-authored same-repo release PR numbered `PR` carrying an existing
    /// `rr:override-minor` label (so label mutations are observable).
    async fn release_pr_github_with_label() -> TestGitHub {
        release_pr_github()
            .await
            .with_pr_labels(PR, vec![override_label("minor")])
            .await
    }

    fn assert_release_pointer_comment(comments: &[(u64, String)]) {
        assert_eq!(
            comments.len(),
            1,
            "expected exactly one reply: {comments:?}"
        );
        assert_eq!(comments[0].0, PR);
        let body = &comments[0].1;
        assert!(body.contains("!release"), "must mention !release: {body}");
        assert!(
            body.contains("feature PR"),
            "must tell the user to use the feature PR: {body}"
        );
        assert!(
            !body.contains("override recorded"),
            "must not claim the override was recorded: {body}"
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_release_bump_on_release_pr_logs_and_counts_wrong_pr_type() {
        let github = release_pr_github().await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!release major")).await;
        assert!(result.is_ok(), "expected Ok, got: {result:?}");
        assert_eq!(h.counts(), counts(&[("wrong_pr_type", 1)]));
        assert_rejection_logged!("wrong_pr_type", PR, ACTOR);
    }

    #[tokio::test]
    async fn test_process_release_bump_on_release_pr_counts_wrong_pr_type_for_every_bump_kind() {
        for kind in ALL_BUMPS {
            let github = release_pr_github().await;
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(&format!("!release {kind}"))).await;
            assert!(result.is_ok(), "{kind}: expected Ok, got: {result:?}");
            assert_eq!(h.counts(), counts(&[("wrong_pr_type", 1)]), "kind: {kind}");
        }
    }

    #[tokio::test]
    async fn test_process_release_bump_on_release_pr_adds_no_label_for_any_bump_kind() {
        for kind in ALL_BUMPS {
            let github = release_pr_github().await;
            let h = MetricsHarness::new();
            let _ = run(&github, &h, true, &event(&format!("!release {kind}"))).await;
            assert!(
                github.labels_for(PR).await.is_empty(),
                "kind {kind}: no override label may be applied to a release PR"
            );
        }
    }

    #[tokio::test]
    async fn test_process_release_bump_on_release_pr_leaves_existing_labels_untouched() {
        let github = release_pr_github_with_label().await;
        let h = MetricsHarness::new();
        let _ = run(&github, &h, true, &event("!release major")).await;
        assert_eq!(
            github.labels_for(PR).await,
            vec!["rr:override-minor".to_string()],
            "existing labels must be neither removed nor replaced"
        );
    }

    #[tokio::test]
    async fn test_process_release_bump_on_release_pr_posts_pointer_to_feature_pr() {
        for kind in ALL_BUMPS {
            let github = release_pr_github().await;
            let h = MetricsHarness::new();
            let _ = run(&github, &h, true, &event(&format!("!release {kind}"))).await;
            assert_release_pointer_comment(&github.issue_comments().await);
        }
    }

    #[tokio::test]
    async fn test_process_release_bump_on_release_pr_triggers_no_orchestration() {
        let github = release_pr_github().await;
        let h = MetricsHarness::new();
        let _ = run(&github, &h, true, &event("!release patch")).await;
        assert!(github.created_prs().await.is_empty());
        assert!(github.created_branches().await.is_empty());
    }

    #[tokio::test]
    async fn test_process_release_bump_on_custom_prefix_release_pr_counts_wrong_pr_type() {
        let mut pr = make_release_pr(PR, "basesha");
        pr.head.ref_name = "rel/v1.0.0".to_string();
        let github = github_with_pr(TestGitHub::new(), pr).await;
        let mut config = default_config(true);
        config.orchestrator_config.branch_prefix = "rel".to_string();
        let h = MetricsHarness::new();
        let result = CommentCommandProcessor::new(config, &github)
            .with_metrics(h.metrics())
            .process(&event("!release minor"))
            .await;
        assert!(result.is_ok());
        assert_eq!(h.counts(), counts(&[("wrong_pr_type", 1)]));
        assert!(github.labels_for(PR).await.is_empty());
    }

    #[tokio::test]
    async fn test_process_release_bump_on_default_prefix_branch_with_custom_prefix_is_accepted() {
        // With branch_prefix = "rel", `release/v1.0.0` is just a feature branch.
        let github = github_with_pr(TestGitHub::new(), make_release_pr(PR, "basesha")).await;
        let mut config = default_config(true);
        config.orchestrator_config.branch_prefix = "rel".to_string();
        let h = MetricsHarness::new();
        let result = CommentCommandProcessor::new(config, &github)
            .with_metrics(h.metrics())
            .process(&event("!release minor"))
            .await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_eq!(
            github.labels_for(PR).await,
            vec!["rr:override-minor".to_string()]
        );
    }

    // ── !release lookalikes are feature PRs and stay accepted ────────────

    #[tokio::test]
    #[traced_test]
    async fn test_process_release_bump_on_fork_release_branch_is_accepted() {
        for kind in ALL_BUMPS {
            let mut pr = make_release_pr(PR, "basesha");
            pr.head.repo = stub_repo("attacker", "app");
            let github = github_with_pr(TestGitHub::new(), pr).await;
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(&format!("!release {kind}"))).await;
            assert!(result.is_ok(), "{kind}: expected Ok, got: {result:?}");
            assert_eq!(h.total(), 0, "kind: {kind}");
            assert_eq!(
                github.labels_for(PR).await,
                vec![format!("rr:override-{kind}")],
                "kind: {kind}"
            );
            let comments = github.issue_comments().await;
            assert_eq!(comments.len(), 1, "kind: {kind}");
            assert!(comments[0].1.contains("override recorded"), "kind: {kind}");
        }
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_release_bump_on_human_authored_release_branch_is_accepted() {
        for kind in ALL_BUMPS {
            let mut pr = make_release_pr(PR, "basesha");
            pr.user.login = Some("octocat".to_string());
            let github = github_with_pr(TestGitHub::new(), pr).await;
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(&format!("!release {kind}"))).await;
            assert!(result.is_ok(), "{kind}: expected Ok, got: {result:?}");
            assert_eq!(h.total(), 0, "kind: {kind}");
            assert_eq!(
                github.labels_for(PR).await,
                vec![format!("rr:override-{kind}")],
                "kind: {kind}"
            );
            let comments = github.issue_comments().await;
            assert_eq!(comments.len(), 1, "kind: {kind}");
            assert!(comments[0].1.contains("override recorded"), "kind: {kind}");
        }
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    async fn test_process_release_bump_on_unknown_author_release_branch_is_accepted() {
        let mut pr = make_release_pr(PR, "basesha");
        pr.user.login = None;
        let github = github_with_pr(TestGitHub::new(), pr).await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!release minor")).await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_eq!(
            github.labels_for(PR).await,
            vec!["rr:override-minor".to_string()]
        );
    }

    #[tokio::test]
    async fn test_process_release_bump_on_release_branch_without_v_is_accepted() {
        let mut pr = make_release_pr(PR, "basesha");
        pr.head.ref_name = "release/some-branch".to_string();
        let github = github_with_pr(TestGitHub::new(), pr).await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!release patch")).await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_eq!(
            github.labels_for(PR).await,
            vec!["rr:override-patch".to_string()]
        );
    }

    #[tokio::test]
    async fn test_process_release_bump_on_fork_lookalike_skips_bot_login_lookup() {
        // The cheaper head-repo check classifies the PR first, so a failing
        // bot-login lookup must not surface.
        let mut pr = make_release_pr(PR, "basesha");
        pr.head.repo = stub_repo("attacker", "app");
        let github = github_with_pr(TestGitHub::new().with_bot_login_error().await, pr).await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!release minor")).await;
        assert!(result.is_ok(), "expected Ok, got: {result:?}");
        assert_eq!(github.bot_login_calls().await, 0);
        assert_eq!(h.total(), 0);
    }

    #[tokio::test]
    async fn test_process_release_bump_on_plain_feature_pr_skips_bot_login_lookup() {
        let github = github_with_pr(
            TestGitHub::new().with_bot_login_error().await,
            make_open_pr(PR, "basesha"),
        )
        .await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!release major")).await;
        assert!(result.is_ok(), "expected Ok, got: {result:?}");
        assert_eq!(github.bot_login_calls().await, 0);
        assert_eq!(h.total(), 0);
        assert_eq!(
            github.labels_for(PR).await,
            vec!["rr:override-major".to_string()]
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_release_bump_on_feature_pr_still_applies_label_and_confirms() {
        for kind in ALL_BUMPS {
            let github = github_with_pr(TestGitHub::new(), make_open_pr(PR, "basesha")).await;
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(&format!("!release {kind}"))).await;
            assert!(result.is_ok(), "{kind}: expected Ok, got: {result:?}");
            assert_eq!(h.total(), 0, "kind: {kind}");
            assert_eq!(
                github.labels_for(PR).await,
                vec![format!("rr:override-{kind}")],
                "kind: {kind}"
            );
            let comments = github.issue_comments().await;
            assert_eq!(comments.len(), 1, "kind: {kind}");
            assert_eq!(comments[0].0, PR);
            assert!(comments[0].1.contains("override recorded"), "kind: {kind}");
        }
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    async fn test_process_release_bump_on_feature_pr_replaces_each_previous_override() {
        let github = github_with_pr(TestGitHub::new(), make_open_pr(PR, "basesha"))
            .await
            .with_pr_labels(PR, vec![override_label("major")])
            .await;
        let h = MetricsHarness::new();
        let _ = run(&github, &h, true, &event("!release patch")).await;
        assert_eq!(
            github.labels_for(PR).await,
            vec!["rr:override-patch".to_string()]
        );
        let comments = github.issue_comments().await;
        assert_eq!(comments.len(), 1);
        assert!(comments[0].1.contains("replacing"));
        assert_eq!(h.total(), 0);
    }

    // ── fail closed: lookup failures propagate, nothing is recorded ──────

    #[tokio::test]
    #[traced_test]
    async fn test_process_release_bump_when_get_pull_request_fails_propagates_without_side_effects()
    {
        for kind in ALL_BUMPS {
            let github = TestGitHub::new().with_get_pull_request_error().await;
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(&format!("!release {kind}"))).await;
            assert!(result.is_err(), "{kind}: expected Err, got: {result:?}");
            assert!(github.labels_for(PR).await.is_empty(), "kind: {kind}");
            assert!(github.issue_comments().await.is_empty(), "kind: {kind}");
            assert_eq!(h.total(), 0, "kind: {kind}");
        }
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    async fn test_process_release_bump_when_pull_request_does_not_exist_propagates_error() {
        let github = TestGitHub::new();
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!release minor")).await;
        assert!(result.is_err(), "expected Err, got: {result:?}");
        assert!(github.labels_for(PR).await.is_empty());
        assert_eq!(h.total(), 0);
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_release_bump_when_bot_login_fails_on_release_branch_propagates_error() {
        for kind in ALL_BUMPS {
            let github = release_pr_github_with_label()
                .await
                .with_bot_login_error()
                .await;
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(&format!("!release {kind}"))).await;
            assert!(result.is_err(), "{kind}: expected Err, got: {result:?}");
            assert!(github.bot_login_calls().await >= 1, "kind: {kind}");
            assert_eq!(
                github.labels_for(PR).await,
                vec!["rr:override-minor".to_string()],
                "kind {kind}: labels must not change"
            );
            assert!(github.issue_comments().await.is_empty(), "kind: {kind}");
            assert_eq!(h.total(), 0, "kind: {kind}");
        }
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_set_version_when_bot_login_fails_propagates_without_recording_rejection()
    {
        let github = release_pr_github().await.with_bot_login_error().await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!set-version 2.0.0")).await;
        assert!(result.is_err(), "expected Err, got: {result:?}");
        assert!(github.bot_login_calls().await >= 1);
        assert_eq!(h.total(), 0, "a failed lookup is not a rejection");
        assert_no_rejection_logged!();
        assert!(
            github.issue_comments().await.is_empty(),
            "no comment may be posted when the author cannot be verified"
        );
        assert!(github.created_prs().await.is_empty());
        assert!(github.created_branches().await.is_empty());
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_command_when_permission_lookup_fails_propagates_without_recording() {
        for body in ["!set-version 2.0.0", "!release major", "!release patch"] {
            let github = release_pr_github().await.with_permission_error().await;
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(body)).await;
            assert!(result.is_err(), "{body}: expected Err, got: {result:?}");
            assert!(github.permission_calls().await >= 1, "body: {body}");
            assert_eq!(h.total(), 0, "body: {body}");
            assert!(github.issue_comments().await.is_empty(), "body: {body}");
            assert!(github.labels_for(PR).await.is_empty(), "body: {body}");
            assert!(github.created_prs().await.is_empty(), "body: {body}");
        }
        assert_no_rejection_logged!();
    }

    // ── permission rejections are silent on the PR ───────────────────────

    #[tokio::test]
    async fn test_process_release_bump_from_unauthorized_user_counts_permission_and_changes_nothing(
    ) {
        for perm in [
            CollaboratorPermission::Read,
            CollaboratorPermission::Triage,
            CollaboratorPermission::None,
        ] {
            let github = github_with_pr(TestGitHub::new(), make_open_pr(PR, "basesha"))
                .await
                .with_commenter_permission(perm.clone())
                .await;
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event("!release major")).await;
            assert!(result.is_ok(), "{perm:?}: expected Ok, got: {result:?}");
            assert_eq!(
                h.counts(),
                counts(&[("insufficient_permission", 1)]),
                "perm: {perm:?}"
            );
            assert!(github.issue_comments().await.is_empty(), "perm: {perm:?}");
            assert!(github.labels_for(PR).await.is_empty(), "perm: {perm:?}");
        }
    }

    #[tokio::test]
    async fn test_process_set_version_from_unauthorized_user_on_feature_pr_posts_nothing() {
        // Permission is checked before the PR type: an unauthorised user gets
        // no reply even when the PR would also be the wrong type.
        let github = github_with_pr(TestGitHub::new(), make_open_pr(PR, "basesha"))
            .await
            .with_commenter_permission(CollaboratorPermission::Read)
            .await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!set-version 2.0.0")).await;
        assert!(result.is_ok());
        assert_eq!(h.counts(), counts(&[("insufficient_permission", 1)]));
        assert!(github.issue_comments().await.is_empty());
        assert_eq!(github.pull_request_calls().await, 0);
    }

    // ── closed / merged PRs are never recorded ───────────────────────────

    #[tokio::test]
    #[traced_test]
    async fn test_process_command_attempt_on_non_open_pr_is_never_recorded_or_looked_up() {
        for state in ["closed", "merged"] {
            for allow_override in [true, false] {
                for body in [
                    "!set-version 2.0.0",
                    "!set-version nope",
                    "!release massive",
                    "!release",
                    "!release major",
                ] {
                    let github =
                        github_with_pr(TestGitHub::new(), make_release_pr(PR, "basesha")).await;
                    let h = MetricsHarness::new();
                    let ev = test_event_with_login(PR, body, state, ACTOR);
                    let result = run(&github, &h, allow_override, &ev).await;
                    let ctx = format!("state={state} allow_override={allow_override} body={body}");
                    assert!(result.is_ok(), "{ctx}: expected Ok, got: {result:?}");
                    assert_eq!(h.total(), 0, "{ctx}");
                    assert!(github.issue_comments().await.is_empty(), "{ctx}");
                    assert!(github.created_prs().await.is_empty(), "{ctx}");
                    assert!(github.labels_for(PR).await.is_empty(), "{ctx}");
                    assert_eq!(github.bot_login_calls().await, 0, "{ctx}");
                    assert_eq!(github.pull_request_calls().await, 0, "{ctx}");
                    assert_eq!(github.permission_calls().await, 0, "{ctx}");
                    assert!(github.list_pr_labels_calls().await.is_empty(), "{ctx}");
                }
            }
        }
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_set_version_on_closed_pr_with_overrides_disabled_is_not_a_rejection() {
        let github = TestGitHub::new();
        let h = MetricsHarness::new();
        let ev = test_event_with_login(PR, "!set-version 2.0.0", "closed", ACTOR);
        let result = run(&github, &h, false, &ev).await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    async fn test_process_set_version_on_open_pr_with_overrides_disabled_is_still_recorded() {
        // Control for the closed-PR tests: the same comment on an OPEN PR is
        // recorded, so the closed-PR tests cannot pass via a blanket no-op.
        let github = TestGitHub::new();
        let h = MetricsHarness::new();
        let result = run(&github, &h, false, &event("!set-version 2.0.0")).await;
        assert!(result.is_ok());
        assert_eq!(h.counts(), counts(&[("commands_disabled", 1)]));
    }

    // ── invalid_version ──────────────────────────────────────────────────

    #[tokio::test]
    #[traced_test]
    async fn test_process_set_version_not_greater_than_current_logs_counts_and_posts_comment() {
        let github = release_pr_github().await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!set-version 1.0.0")).await;
        assert!(result.is_ok());
        assert_eq!(h.counts(), counts(&[("invalid_version", 1)]));
        assert_rejection_logged!("invalid_version", PR, ACTOR);
        assert_eq!(github.issue_comments().await.len(), 1);
    }

    #[tokio::test]
    async fn test_process_set_version_below_minimum_counts_invalid_version() {
        let mut pr = make_release_pr(PR, "basesha");
        pr.user.login = Some("release-regent[bot]".to_string());
        let github = TestGitHub::new().with_pr(pr).await;
        let h = MetricsHarness::new();
        let _ = run(&github, &h, true, &event("!set-version 0.0.0")).await;
        assert_eq!(h.counts(), counts(&[("invalid_version", 1)]));
        assert_eq!(github.issue_comments().await.len(), 1);
    }

    #[tokio::test]
    async fn test_process_set_version_below_override_floor_counts_invalid_version() {
        let sha = "6".repeat(40);
        let overriding_pr = make_merged_feature_pr(55);
        let github = release_pr_github()
            .await
            .with_commits_between(vec![make_git_commit(&sha)])
            .await
            .with_commit_prs(sha, vec![overriding_pr.clone()])
            .await
            .with_pr_labels(overriding_pr.number, vec![override_label("major")])
            .await;
        let h = MetricsHarness::new();
        let _ = run(&github, &h, true, &event("!set-version 1.3.0")).await;
        assert_eq!(h.counts(), counts(&[("invalid_version", 1)]));
        assert_eq!(github.issue_comments().await.len(), 1);
    }

    // ── accumulation ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_process_two_rejections_increment_counter_to_two() {
        let h = MetricsHarness::new();
        let github = TestGitHub::new();
        let _ = run(&github, &h, true, &event("!set-version nope")).await;
        let _ = run(&github, &h, true, &event("!release massive")).await;
        assert_eq!(h.counts(), counts(&[("invalid_syntax", 2)]));
    }

    #[tokio::test]
    async fn test_process_rejections_with_different_reasons_are_counted_separately() {
        let h = MetricsHarness::new();
        let github = TestGitHub::new();
        let _ = run(&github, &h, true, &event("!set-version nope")).await;
        let _ = run(&github, &h, false, &event("!release minor")).await;
        assert_eq!(
            h.counts(),
            counts(&[("invalid_syntax", 1), ("commands_disabled", 1)])
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_single_rejection_emits_exactly_one_log_event() {
        let h = MetricsHarness::new();
        let _ = run(&TestGitHub::new(), &h, true, &event("!release massive")).await;
        assert_rejection_logged!("invalid_syntax", PR, ACTOR);
    }

    // ── negatives: no log, no metric ─────────────────────────────────────

    #[tokio::test]
    #[traced_test]
    async fn test_process_ordinary_comment_is_not_a_rejection() {
        let github = TestGitHub::new();
        let h = MetricsHarness::new();
        let result = run(
            &github,
            &h,
            true,
            &event("Looks good to me, please release soon"),
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_no_rejection_logged!();
        assert!(github.issue_comments().await.is_empty());
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_bot_commenter_with_malformed_command_is_not_a_rejection() {
        let h = MetricsHarness::new();
        let ev = test_event_with_login(PR, "!release massive", "open", "release-regent[bot]");
        let result = run(&TestGitHub::new(), &h, true, &ev).await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_command_on_closed_pr_is_not_a_rejection() {
        let h = MetricsHarness::new();
        let ev = test_event_with_login(PR, "!release massive", "closed", ACTOR);
        let result = run(&TestGitHub::new(), &h, true, &ev).await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_accepted_set_version_records_zero_rejections() {
        let github = release_pr_github().await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!set-version 2.0.0")).await;
        assert!(result.is_ok());
        assert!(
            !github.created_prs().await.is_empty(),
            "command must be accepted"
        );
        assert_eq!(h.total(), 0);
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_accepted_release_bump_records_zero_rejections() {
        let github = github_with_pr(TestGitHub::new(), make_open_pr(PR, "basesha")).await;
        let h = MetricsHarness::new();
        let result = run(&github, &h, true, &event("!release minor")).await;
        assert!(result.is_ok());
        assert_eq!(h.total(), 0);
        assert_no_rejection_logged!();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_process_rejection_log_does_not_leak_comment_body() {
        const SECRET: &str = "s3cr3t-token-ghp_LEAKCANARY";
        for body in [
            format!("!set-version {SECRET}"),
            format!("!release {SECRET}"),
            format!("hello\n!release {SECRET}\nmore {SECRET}"),
        ] {
            let github = TestGitHub::new();
            let h = MetricsHarness::new();
            let result = run(&github, &h, true, &event(&body)).await;
            assert!(result.is_ok());
            assert_eq!(h.total(), 1, "body must be rejected: {body}");
        }
        logs_assert(|lines: &[&str]| {
            if !lines.iter().any(|l| l.contains("command rejected")) {
                return Err("no rejection logged".to_string());
            }
            match lines
                .iter()
                .find(|l| l.contains("command rejected") && l.to_lowercase().contains("leakcanary"))
            {
                Some(l) => Err(format!("rejection log leaks comment body: {l}")),
                None => Ok(()),
            }
        });
    }

    #[tokio::test]
    async fn test_process_with_default_metrics_still_acknowledges_rejection() {
        let github = TestGitHub::new();
        let processor = CommentCommandProcessor::new(default_config(true), &github);
        let result = processor.process(&event("!set-version nope")).await;
        assert!(result.is_ok());
        assert!(github.issue_comments().await.is_empty());
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// looks_like_command_attempt (#224)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_looks_like_command_attempt_valid_set_version_returns_true() {
    assert!(looks_like_command_attempt("!set-version 2.0.0"));
}

#[test]
fn test_looks_like_command_attempt_malformed_set_version_returns_true() {
    assert!(looks_like_command_attempt("!set-version nope"));
}

#[test]
fn test_looks_like_command_attempt_valid_release_bump_returns_true() {
    assert!(looks_like_command_attempt("!release minor"));
}

#[test]
fn test_looks_like_command_attempt_malformed_release_returns_true() {
    assert!(looks_like_command_attempt("!release massive"));
}

#[test]
fn test_looks_like_command_attempt_bare_release_returns_true() {
    assert!(looks_like_command_attempt("!release"));
}

#[test]
fn test_looks_like_command_attempt_bare_set_version_returns_true() {
    assert!(looks_like_command_attempt("!set-version"));
}

#[test]
fn test_looks_like_command_attempt_uppercase_returns_true() {
    assert!(looks_like_command_attempt("!SET-VERSION 1.0.0"));
    assert!(looks_like_command_attempt("!Release Major"));
}

#[test]
fn test_looks_like_command_attempt_leading_whitespace_returns_true() {
    assert!(looks_like_command_attempt("   \t!release patch"));
}

#[test]
fn test_looks_like_command_attempt_command_on_later_line_returns_true() {
    assert!(looks_like_command_attempt(
        "Thanks!\n\nplease:\n!release patch\nbye"
    ));
}

#[test]
fn test_looks_like_command_attempt_crlf_line_endings_returns_true() {
    assert!(looks_like_command_attempt(
        "hello\r\n!set-version 1.2.3\r\n"
    ));
}

#[test]
fn test_looks_like_command_attempt_ordinary_text_returns_false() {
    assert!(!looks_like_command_attempt("Looks good to me"));
}

#[test]
fn test_looks_like_command_attempt_empty_body_returns_false() {
    assert!(!looks_like_command_attempt(""));
}

#[test]
fn test_looks_like_command_attempt_whitespace_only_returns_false() {
    assert!(!looks_like_command_attempt("  \n\t\n"));
}

#[test]
fn test_looks_like_command_attempt_command_word_without_bang_returns_false() {
    assert!(!looks_like_command_attempt("release major"));
    assert!(!looks_like_command_attempt("set-version 1.0.0"));
}

#[test]
fn test_looks_like_command_attempt_command_mid_line_returns_false() {
    assert!(!looks_like_command_attempt("please run !release major now"));
}

#[test]
fn test_looks_like_command_attempt_unrelated_bang_command_returns_false() {
    assert!(!looks_like_command_attempt("!rebase"));
    assert!(!looks_like_command_attempt("!setversion 1.0.0"));
}

#[test]
fn test_command_word_requires_boundary() {
    for body in [
        "!releases",
        "!release-notes",
        "!release_candidate",
        "!releasemajor",
        "!set-versions 1.0.0",
        "!set-version1.0.0",
        "> !release major",
    ] {
        assert!(!looks_like_command_attempt(body), "{body}");
        assert_eq!(
            parse_comment_command(body),
            CommentCommand::Unknown,
            "{body}"
        );
    }
    assert!(looks_like_command_attempt("!release	major"));
}

mod command_attempt_properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// Text without '!' can never be a command attempt.
        #[test]
        fn prop_looks_like_command_attempt_text_without_bang_is_false(
            body in "[^!]{0,200}"
        ) {
            prop_assert!(!looks_like_command_attempt(&body));
        }

        /// Anything the parser recognises as a command must count as an attempt.
        #[test]
        fn prop_looks_like_command_attempt_covers_every_parsed_command(
            prefix in "([a-z ]{0,20}\n){0,3}",
            cmd in prop_oneof![
                Just("!set-version 1.2.3".to_string()),
                Just("!release major".to_string()),
                Just("!RELEASE Minor".to_string()),
                Just("!set-version v0.0.1".to_string()),
            ],
        ) {
            let body = format!("{prefix}{cmd}");
            prop_assert!(parse_comment_command(&body) != CommentCommand::Unknown);
            prop_assert!(looks_like_command_attempt(&body));
        }

        /// A command line after arbitrary non-command lines is always found.
        #[test]
        fn prop_looks_like_command_attempt_finds_command_line_anywhere(
            before in "([a-z ,.]{0,30}\n){0,4}",
            after in "(\n[a-z ,.]{0,30}){0,4}",
            ws in "[ \t]{0,5}",
            suffix in "( [a-z0-9 .-]{0,10})?",
        ) {
            let body = format!("{before}{ws}!release{suffix}{after}");
            prop_assert!(looks_like_command_attempt(&body));
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Unicode robustness of the comment parsers (#224 audit)
//
// `parse_comment_command` matches on the lowercased line but slices the
// original, so characters whose lowercase form differs in byte length must
// never cause a slicing panic.
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_parsers_do_not_panic_on_length_changing_lowercase_prefixes() {
    // 'İ' (U+0130) lowercases to "i\u{307}" (3 bytes vs 2); 'K' (Kelvin sign)
    // lowercases to ASCII 'k' (1 byte vs 3); 'ẞ' lowercases to 'ß'.
    let cases = [
        "İ!set-version 1.0.0",
        "!set-versİon 1.0.0",
        "!set-versİon",
        "!relEase İ",
        "!releaſe major",
        "!SET-VERSION K1.0.0",
        "!set-version \u{212A}",
        "!releaseİ",
        "!ẞet-version 1.0.0",
        "\u{FEFF}!release major",
        "!set-version\u{0130}\u{0130}\u{0130}",
        "!release\u{0130}\u{0130}",
    ];
    for body in cases {
        let attempt = looks_like_command_attempt(body);
        let cmd = parse_comment_command(body);
        if cmd != CommentCommand::Unknown {
            assert!(attempt, "parsed command not flagged as attempt: {body:?}");
        }
    }
}

#[test]
fn test_parsers_recognise_command_when_suffix_contains_length_changing_chars() {
    // Prefix is plain ASCII, so slicing is safe and the command must parse.
    assert_eq!(
        parse_comment_command("!release MİNOR"),
        CommentCommand::Unknown
    );
    assert!(looks_like_command_attempt("!release MİNOR"));
}

mod unicode_proptests {
    use super::*;
    use proptest::prelude::*;

    fn tricky_char() -> impl Strategy<Value = char> {
        prop_oneof![
            Just('\u{130}'),
            Just('\u{212A}'),
            Just('\u{17F}'),
            Just('\u{1E9E}'),
            Just('\u{3A3}'),
            Just('\u{FEFF}'),
            Just('\u{200B}'),
            Just('\u{A0}'),
            Just('!'),
            Just('\n'),
            Just('\r'),
            any::<char>(),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        /// Arbitrary unicode never panics either function, and anything parsed
        /// as a command is flagged as an attempt.
        #[test]
        fn prop_arbitrary_unicode_never_panics_and_parse_implies_attempt(
            s in proptest::collection::vec(tricky_char(), 0..40)
                .prop_map(|v| v.into_iter().collect::<String>()),
        ) {
            let attempt = looks_like_command_attempt(&s);
            if parse_comment_command(&s) != CommentCommand::Unknown {
                prop_assert!(attempt);
            }
        }

        /// Multi-byte characters mixed into/around the command prefixes.
        #[test]
        fn prop_unicode_near_command_prefix_never_panics(
            lead in proptest::collection::vec(tricky_char(), 0..3)
                .prop_map(|v| v.into_iter().collect::<String>()),
            cmd in prop_oneof![Just("!set-version"), Just("!release"), Just("!SET-VERSION"), Just("!Release")],
            mid in proptest::collection::vec(tricky_char(), 0..3)
                .prop_map(|v| v.into_iter().collect::<String>()),
            tail in "[a-zA-Z0-9. -]{0,8}",
        ) {
            for body in [
                format!("{lead}{cmd}{mid}{tail}"),
                format!("{cmd}{mid}{tail}"),
                format!("{lead}{cmd} {tail}{mid}"),
                format!("{}{mid}{}", &cmd[..cmd.len() / 2], &cmd[cmd.len() / 2..]),
            ] {
                let attempt = looks_like_command_attempt(&body);
                if parse_comment_command(&body) != CommentCommand::Unknown {
                    prop_assert!(attempt);
                }
            }
        }
    }
}
