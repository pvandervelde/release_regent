use super::*;
use async_trait::async_trait;
use chrono::Utc;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use traits::event_source::{
    EventSource, EventSourceKind, EventType, ProcessingEvent, RepositoryInfo,
};

// ─────────────────────────────────────────────────────────────────────────────
// Inline test doubles (avoids cross-crate type identity issues)
// ─────────────────────────────────────────────────────────────────────────────

/// No-op `MergedPullRequestHandler` for loop-infrastructure tests that do not
/// exercise the processor itself.  Always returns `Ok(())`.
struct NoopMergedPRHandler;

#[async_trait]
impl MergedPullRequestHandler for NoopMergedPRHandler {
    async fn handle_merged_pull_request(&self, _event: &ProcessingEvent) -> CoreResult<()> {
        Ok(())
    }
}

/// Spy `MergedPullRequestHandler` that records every event it receives so
/// tests can verify the loop actually invokes the handler.
#[derive(Clone, Default)]
struct SpyMergedPRHandler {
    received: Arc<Mutex<Vec<String>>>,
    received_release_pr: Arc<Mutex<Vec<String>>>,
    received_activity: Arc<Mutex<Vec<String>>>,
}

impl SpyMergedPRHandler {
    fn new() -> Self {
        Self::default()
    }

    async fn received_event_ids(&self) -> Vec<String> {
        self.received.lock().await.clone()
    }

    async fn received_release_pr_event_ids(&self) -> Vec<String> {
        self.received_release_pr.lock().await.clone()
    }

    async fn received_activity_event_ids(&self) -> Vec<String> {
        self.received_activity.lock().await.clone()
    }
}

#[async_trait]
impl MergedPullRequestHandler for SpyMergedPRHandler {
    async fn handle_merged_pull_request(&self, event: &ProcessingEvent) -> CoreResult<()> {
        self.received.lock().await.push(event.event_id.clone());
        Ok(())
    }

    async fn handle_release_pr_merged(&self, event: &ProcessingEvent) -> CoreResult<()> {
        self.received_release_pr
            .lock()
            .await
            .push(event.event_id.clone());
        Ok(())
    }

    async fn handle_pull_request_activity(&self, event: &ProcessingEvent) -> CoreResult<()> {
        self.received_activity
            .lock()
            .await
            .push(event.event_id.clone());
        Ok(())
    }
}

/// Minimal in-process `EventSource` for unit tests in this crate.
///
/// Using `release_regent_testing::MockEventSource` directly in `lib_tests.rs`
/// causes a type-identity mismatch: the testing crate is compiled against the
/// *library* artifact of `release_regent_core`, while test code here is
/// compiled as part of that same crate. Defining the mock locally ensures all
/// types come from a single compilation unit.
#[derive(Clone)]
struct TestEventSource {
    events: Arc<Mutex<VecDeque<ProcessingEvent>>>,
    acked: Arc<Mutex<Vec<String>>>,
    rejected: Arc<Mutex<Vec<(String, bool)>>>,
    /// `std::sync::Mutex` so `inject_error` can be called from sync test setup.
    next_error: Arc<StdMutex<Option<CoreError>>>,
}

impl TestEventSource {
    fn new(events: Vec<ProcessingEvent>) -> Self {
        Self {
            events: Arc::new(Mutex::new(events.into())),
            acked: Arc::new(Mutex::new(vec![])),
            rejected: Arc::new(Mutex::new(vec![])),
            next_error: Arc::new(StdMutex::new(None)),
        }
    }

    fn empty() -> Self {
        Self::new(vec![])
    }

    /// Inject a one-shot error to be returned by the next `next_event` call.
    ///
    /// Callable from synchronous test setup (before the async loop is spawned).
    fn inject_error(&self, error: CoreError) {
        *self.next_error.lock().unwrap() = Some(error);
    }

    async fn acknowledged_ids(&self) -> Vec<String> {
        self.acked.lock().await.clone()
    }

    async fn rejected_ids(&self) -> Vec<(String, bool)> {
        self.rejected.lock().await.clone()
    }

    async fn remaining_count(&self) -> usize {
        self.events.lock().await.len()
    }
}

#[async_trait]
impl EventSource for TestEventSource {
    async fn next_event(&self) -> CoreResult<Option<ProcessingEvent>> {
        // Check injected error first (sync lock, no await required).
        let maybe_err = self.next_error.lock().unwrap().take();
        if let Some(e) = maybe_err {
            return Err(e);
        }
        Ok(self.events.lock().await.pop_front())
    }

    async fn acknowledge(&self, event_id: &str) -> CoreResult<()> {
        self.acked.lock().await.push(event_id.to_string());
        Ok(())
    }

    async fn reject(&self, event_id: &str, permanent: bool) -> CoreResult<()> {
        self.rejected
            .lock()
            .await
            .push((event_id.to_string(), permanent));
        Ok(())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn test_repo() -> RepositoryInfo {
    RepositoryInfo {
        owner: "acme".to_string(),
        name: "app".to_string(),
        default_branch: "main".to_string(),
    }
}

fn make_test_event(id: &str, event_type: EventType) -> ProcessingEvent {
    ProcessingEvent {
        event_id: id.to_string(),
        correlation_id: format!("corr-{id}"),
        event_type,
        repository: test_repo(),
        payload: serde_json::json!({}),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

/// Poll `acknowledged_ids()` until it contains at least `expected_count`
/// entries, or the deadline expires.  Cancels `token` once done so the loop
/// under test exits.  Returns the final acknowledged list.
async fn wait_for_acks(
    source: &TestEventSource,
    expected_count: usize,
    token: &CancellationToken,
) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let acked = source.acknowledged_ids().await;
        if acked.len() >= expected_count {
            token.cancel();
            return acked;
        }
        if tokio::time::Instant::now() >= deadline {
            token.cancel();
            return acked;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// ReleaseRegent smoke tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_release_regent_creation() {
    let config = config::ReleaseRegentConfig::default();
    let regent = ReleaseRegent::new(config);

    assert_eq!(regent.config().core.version_prefix, "v");
    assert_eq!(regent.config().core.branches.main, "main");
}

// ─────────────────────────────────────────────────────────────────────────────
// run_event_loop tests
// ─────────────────────────────────────────────────────────────────────────────

/// A pre-cancelled token causes the loop to return immediately without
/// consuming any events.
#[tokio::test]
async fn test_run_event_loop_exits_immediately_when_token_precancelled() {
    let token = CancellationToken::new();
    token.cancel();

    let source = TestEventSource::new(vec![make_test_event(
        "evt-never",
        EventType::PullRequestMerged,
    )]);

    let result = run_event_loop(&source, &NoopMergedPRHandler, token).await;
    assert!(result.is_ok());
    // Event was never consumed because the token was already cancelled.
    assert_eq!(source.remaining_count().await, 1);
    assert!(source.acknowledged_ids().await.is_empty());
}

/// A single `PullRequestMerged` event is processed and acknowledged.
#[tokio::test]
async fn test_run_event_loop_acknowledges_pull_request_merged_event() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![make_test_event(
        "evt-pr-1",
        EventType::PullRequestMerged,
    )]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &NoopMergedPRHandler, loop_token).await
    });

    let acked = wait_for_acks(&source, 1, &token).await;
    loop_handle.await.unwrap().unwrap();
    assert_eq!(acked, vec!["evt-pr-1"]);
    assert!(source.rejected_ids().await.is_empty());
}

/// A single `ReleasePrMerged` event is processed and acknowledged.
#[tokio::test]
async fn test_run_event_loop_acknowledges_release_pr_merged_event() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![make_test_event(
        "evt-rel-1",
        EventType::ReleasePrMerged,
    )]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &NoopMergedPRHandler, loop_token).await
    });

    let acked = wait_for_acks(&source, 1, &token).await;
    loop_handle.await.unwrap().unwrap();
    assert_eq!(acked, vec!["evt-rel-1"]);
    assert!(source.rejected_ids().await.is_empty());
}

/// `PullRequestCommentReceived` events are acknowledged.
#[tokio::test]
async fn test_run_event_loop_acknowledges_pr_comment_event() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![make_test_event(
        "evt-comment-1",
        EventType::PullRequestCommentReceived,
    )]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &NoopMergedPRHandler, loop_token).await
    });

    let acked = wait_for_acks(&source, 1, &token).await;
    loop_handle.await.unwrap().unwrap();
    assert_eq!(acked, vec!["evt-comment-1"]);
    assert!(source.rejected_ids().await.is_empty());
}

/// Unknown event types are acknowledged (logged-and-dropped, not errors).
#[tokio::test]
async fn test_run_event_loop_acknowledges_unknown_event_type() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![make_test_event(
        "evt-unknown-1",
        EventType::Unknown("novel_event".to_string()),
    )]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &NoopMergedPRHandler, loop_token).await
    });

    let acked = wait_for_acks(&source, 1, &token).await;
    loop_handle.await.unwrap().unwrap();
    assert_eq!(acked, vec!["evt-unknown-1"]);
    assert!(source.rejected_ids().await.is_empty());
}

/// Multiple events are processed in FIFO order and all acknowledged.
#[tokio::test]
async fn test_run_event_loop_processes_multiple_events_in_order() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![
        make_test_event("evt-a", EventType::PullRequestMerged),
        make_test_event("evt-b", EventType::ReleasePrMerged),
        make_test_event("evt-c", EventType::PullRequestMerged),
    ]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &NoopMergedPRHandler, loop_token).await
    });

    let acked = wait_for_acks(&source, 3, &token).await;
    loop_handle.await.unwrap().unwrap();
    assert_eq!(acked, vec!["evt-a", "evt-b", "evt-c"]);
    assert!(source.rejected_ids().await.is_empty());
}

/// A transient source error is logged and the loop continues; the event
/// that follows the error is still processed and acknowledged.
#[tokio::test]
async fn test_run_event_loop_continues_after_source_error() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![make_test_event(
        "evt-after-err",
        EventType::PullRequestMerged,
    )]);
    source.inject_error(CoreError::network("transient source failure"));
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &NoopMergedPRHandler, loop_token).await
    });

    let acked = wait_for_acks(&source, 1, &token).await;
    loop_handle.await.unwrap().unwrap();
    assert_eq!(acked, vec!["evt-after-err"]);
    assert!(source.rejected_ids().await.is_empty());
}

/// An empty source with a cancellation token exits cleanly.
#[tokio::test]
async fn test_run_event_loop_empty_source_exits_cleanly() {
    let token = CancellationToken::new();
    let source = TestEventSource::empty();
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &NoopMergedPRHandler, loop_token).await
    });

    // Nothing to wait for; cancel immediately and let the loop exit cleanly.
    tokio::time::sleep(Duration::from_millis(50)).await;
    token.cancel();

    loop_handle.await.unwrap().unwrap();
    assert!(source.acknowledged_ids().await.is_empty());
    assert!(source.rejected_ids().await.is_empty());
}

// ─────────────────────────────────────────────────────────────────────────────
// handle_merged_pull_request tests — inline test doubles
// ─────────────────────────────────────────────────────────────────────────────
//
// Using cross-crate mocks from `release_regent_testing` in this file causes
// E0277 (cross-crate type identity) so all three trait doubles are defined
// inline here.

// ─────────────────────────────────────────────────────────────────────────────
// Event loop wiring test — verifies handler is called for PullRequestMerged
// ─────────────────────────────────────────────────────────────────────────────

/// `run_event_loop` invokes the `MergedPullRequestHandler` for every
/// `PullRequestMerged` event and does NOT invoke it for other event types.
#[tokio::test]
async fn test_run_event_loop_calls_handler_for_pull_request_merged_events() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![
        make_test_event("evt-pr-a", EventType::PullRequestMerged),
        make_test_event("evt-pr-b", EventType::PullRequestMerged),
        make_test_event("evt-release", EventType::ReleasePrMerged),
    ]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let handler = SpyMergedPRHandler::new();
    let handler_for_loop = handler.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &handler_for_loop, loop_token).await
    });

    let acked = wait_for_acks(&source, 3, &token).await;
    loop_handle.await.unwrap().unwrap();

    // All three events must be acknowledged.
    assert_eq!(acked.len(), 3);

    // The handler should have been called only for the two PullRequestMerged events.
    let handled = handler.received_event_ids().await;
    assert_eq!(handled, vec!["evt-pr-a", "evt-pr-b"]);

    // The release PR merged handler should have been called for the ReleasePrMerged event.
    let release_handled = handler.received_release_pr_event_ids().await;
    assert_eq!(release_handled, vec!["evt-release"]);
}

/// `run_event_loop` dispatches `PullRequestOpened` events to
/// `handle_pull_request_activity` and acknowledges them.
#[tokio::test]
async fn test_run_event_loop_dispatches_pull_request_opened_to_activity_handler() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![make_test_event(
        "evt-opened",
        EventType::PullRequestOpened,
    )]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let handler = SpyMergedPRHandler::new();
    let handler_for_loop = handler.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &handler_for_loop, loop_token).await
    });

    let acked = wait_for_acks(&source, 1, &token).await;
    loop_handle.await.unwrap().unwrap();

    assert_eq!(acked, vec!["evt-opened"]);
    let activity = handler.received_activity_event_ids().await;
    assert_eq!(activity, vec!["evt-opened"]);
    // Ensure the merged-PR handler was NOT called.
    assert!(handler.received_event_ids().await.is_empty());
}

/// `run_event_loop` dispatches `PullRequestUpdated` events to
/// `handle_pull_request_activity` and acknowledges them.
#[tokio::test]
async fn test_run_event_loop_dispatches_pull_request_updated_to_activity_handler() {
    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![make_test_event(
        "evt-updated",
        EventType::PullRequestUpdated,
    )]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let handler = SpyMergedPRHandler::new();
    let handler_for_loop = handler.clone();

    let loop_handle = tokio::spawn(async move {
        run_event_loop(&source_for_loop, &handler_for_loop, loop_token).await
    });

    let acked = wait_for_acks(&source, 1, &token).await;
    loop_handle.await.unwrap().unwrap();

    assert_eq!(acked, vec!["evt-updated"]);
    let activity = handler.received_activity_event_ids().await;
    assert_eq!(activity, vec!["evt-updated"]);
    assert!(handler.received_event_ids().await.is_empty());
}

/// A `PullRequestMerged` event whose handler returns an error is rejected.
#[tokio::test]
async fn test_run_event_loop_rejects_event_when_handler_fails() {
    #[derive(Clone)]
    struct FailingHandler;

    #[async_trait]
    impl MergedPullRequestHandler for FailingHandler {
        async fn handle_merged_pull_request(&self, _event: &ProcessingEvent) -> CoreResult<()> {
            Err(CoreError::invalid_input("pr", "simulated handler failure"))
        }
    }

    let token = CancellationToken::new();
    let source = TestEventSource::new(vec![make_test_event(
        "evt-fail",
        EventType::PullRequestMerged,
    )]);
    let source_for_loop = source.clone();
    let loop_token = token.clone();

    let loop_handle =
        tokio::spawn(
            async move { run_event_loop(&source_for_loop, &FailingHandler, loop_token).await },
        );

    // Wait for the rejection to land.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !source.rejected_ids().await.is_empty() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    token.cancel();
    loop_handle.await.unwrap().unwrap();

    let rejected = source.rejected_ids().await;
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].0, "evt-fail");
    // InvalidInput is not retryable → permanent = true.
    assert!(rejected[0].1, "expected permanent rejection");
    assert!(source.acknowledged_ids().await.is_empty());
}

use std::collections::HashMap;
use traits::{
    configuration_provider::{
        ConfigurationProvider, ConfigurationSource, LoadOptions, RepositoryConfig, ValidationResult,
    },
    git_operations::{
        GetCommitsOptions, GitCommit, GitOperations, GitRepository, GitTag, GitTagType,
        GitUser as GitOpsUser, ListTagsOptions,
    },
    github_operations::{
        CreatePullRequestParams, CreateReleaseParams, GitHubOperations, GitUser, Label,
        PullRequest, PullRequestBranch, Release, Repository, Tag, UpdateReleaseParams,
    },
    version_calculator::{
        CalculationOptions, ChangelogEntry, CommitAnalysis, ValidationRules, VersionBump,
        VersionCalculationResult, VersionCalculator, VersionContext,
        VersioningStrategy as VCalcStrategy,
    },
};
use versioning::SemanticVersion;

// ── Shared helpers ─────────────────────────────────────────────────────────

fn make_repo() -> Repository {
    Repository {
        clone_url: "https://github.com/acme/app".into(),
        default_branch: "main".into(),
        description: None,
        full_name: "acme/app".into(),
        homepage: None,
        id: 1,
        name: "app".into(),
        owner: "acme".into(),
        private: false,
        ssh_url: "git@github.com:acme/app.git".into(),
    }
}

fn make_pr(number: u64, branch: &str, title: &str) -> PullRequest {
    let repo = make_repo();
    let user = GitUser {
        email: "bot@example.com".into(),
        login: Some("release-regent[bot]".into()),
        name: "Bot".into(),
    };
    PullRequest {
        base: PullRequestBranch {
            ref_name: "main".into(),
            repo: repo.clone(),
            sha: "base000000000000000000000000000000000000".into(),
        },
        body: Some("## Changelog\n\nInitial entry.".into()),
        created_at: Utc::now(),
        draft: false,
        head: PullRequestBranch {
            ref_name: branch.to_string(),
            repo,
            sha: "head000000000000000000000000000000000000".into(),
        },
        merged_at: None,
        number,
        state: "open".into(),
        title: title.to_string(),
        updated_at: Utc::now(),
        user,
    }
}

/// Build a (now-merged and closed) pull request — used by task #211 Fix D
/// tests to populate `list_pull_requests_for_commit` responses for the
/// release-ship-time override-label cleanup scan, where only PRs with
/// `merged_at.is_some()` may be considered (Fix A).
fn make_merged_pr(number: u64, branch: &str, title: &str) -> PullRequest {
    let repo = make_repo();
    let user = GitUser {
        email: "bot@example.com".into(),
        login: Some("release-regent[bot]".into()),
        name: "Bot".into(),
    };
    let now = Utc::now();
    PullRequest {
        base: PullRequestBranch {
            ref_name: "main".into(),
            repo: repo.clone(),
            sha: "base000000000000000000000000000000000000".into(),
        },
        body: Some("## Changelog\n\nInitial entry.".into()),
        created_at: now,
        draft: false,
        head: PullRequestBranch {
            ref_name: branch.to_string(),
            repo,
            sha: "head000000000000000000000000000000000000".into(),
        },
        merged_at: Some(now),
        number,
        state: "closed".into(),
        title: title.to_string(),
        updated_at: now,
        user,
    }
}

fn make_git_commit(sha: &str) -> GitCommit {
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
        message: "feat: test commit".into(),
        subject: "feat: test commit".into(),
        body: None,
        parents: vec![],
        files: vec![],
    }
}

// ── TestGitHubForLib ────────────────────────────────────────────────────────

#[derive(Clone)]
struct TestGitHubForLib {
    tags: Vec<GitTag>,
    existing_prs: Vec<PullRequest>,
    /// Returned by `search_pull_requests` (independently configurable from
    /// `existing_prs` which drives `list_pull_requests`).
    search_results: Vec<PullRequest>,
    /// Labels keyed by PR / issue number (drives `list_pr_labels`).
    pr_labels: HashMap<u64, Vec<Label>>,
    created_prs: Arc<Mutex<Vec<(String, String, String)>>>, // (branch, title, body)
    /// Records the `draft` flag passed to `create_pull_request` for every
    /// call, in order.  Kept separate from `created_prs` so that tuple's
    /// shape (destructured by many existing tests) never has to change.
    created_pr_drafts: Arc<Mutex<Vec<bool>>>,
    /// Records every `Release` produced by `create_release`, in order.
    created_releases: Arc<Mutex<Vec<Release>>>,
    create_branch_calls: Arc<Mutex<Vec<String>>>,
    /// Records every `(issue_number, label_name)` passed to `remove_label`.
    removed_labels: Arc<Mutex<Vec<(u64, String)>>>,
    /// Records every `(issue_number, body)` passed to `create_issue_comment`.
    issue_comments: Arc<Mutex<Vec<(u64, String)>>>,
    /// Pre-seeded issue comments returned by `list_issue_comments`, keyed by
    /// PR/issue number.  Each call returns the vec for that number (or empty).
    stored_issue_comments: HashMap<u64, Vec<crate::traits::github_operations::IssueComment>>,
    /// Records every `(comment_id, body)` passed to `update_issue_comment`.
    update_comment_calls: Arc<Mutex<Vec<(u64, String)>>>,
    /// When set, `search_pull_requests` returns an error if the query
    /// contains this label name.  Other searches succeed normally.
    fail_search_for_label: Option<String>,
    /// When set, `remove_label` returns a network error for the specified PR number.
    fail_remove_label_for_pr: Option<u64>,
    /// When set, `create_issue_comment` returns a network error for the specified
    /// PR / issue number.
    fail_comment_for_pr: Option<u64>,
    /// When set, `list_pr_labels` returns a `CoreError::GitHub` for the
    /// specified PR / issue number.
    fail_list_labels_for_pr: Option<u64>,
    /// Commits returned by `get_commits_between` (task #211 override-floor
    /// historical scan — ignores the actual `base`/`head` arguments,
    /// consistent with this test double's existing simplifications).
    commits_between: Vec<GitCommit>,
    /// Pull requests associated with a given commit SHA, keyed by SHA —
    /// drives `list_pull_requests_for_commit` (task #211).
    commit_prs: HashMap<String, Vec<PullRequest>>,
    /// When set, `list_pull_requests_for_commit` returns a `CoreError::GitHub`
    /// for the specified commit SHA.
    fail_list_prs_for_commit: Option<String>,
    /// Every `(base, head)` argument pair passed to `get_commits_between`, in
    /// call order.
    get_commits_between_calls: Arc<Mutex<Vec<(String, String)>>>,
    /// Every commit SHA passed to `list_pull_requests_for_commit`, in call order.
    list_prs_for_commit_calls: Arc<Mutex<Vec<String>>>,
    /// Records the name of every `list_tags`, `create_tag`, and
    /// `create_release` call, in call order. Used to verify that
    /// `process_release_pr_merged` resolves the previous release version
    /// (via `list_tags`) BEFORE invoking `ReleaseAutomator::automate` (which
    /// calls `create_tag` / `create_release`) — task #211 Fix D ordering
    /// requirement. If these calls were reordered, the override-floor scan
    /// would see the newly-created tag instead of the previous one.
    call_log: Arc<Mutex<Vec<&'static str>>>,
    /// Bot login returned by `get_app_bot_login` (`None` = `release-regent[bot]`).
    bot_login: Option<String>,
    /// Whether `get_app_bot_login` should fail.
    bot_login_error: bool,
    /// Number of `get_app_bot_login` calls.
    bot_login_calls: Arc<Mutex<u32>>,
    /// Recorded `delete_branch` calls.
    delete_branch_calls: Arc<Mutex<Vec<String>>>,
}

impl TestGitHubForLib {
    fn new_empty() -> Self {
        Self {
            tags: vec![],
            existing_prs: vec![],
            search_results: vec![],
            pr_labels: HashMap::new(),
            created_prs: Arc::new(Mutex::new(vec![])),
            created_pr_drafts: Arc::new(Mutex::new(vec![])),
            created_releases: Arc::new(Mutex::new(vec![])),
            create_branch_calls: Arc::new(Mutex::new(vec![])),
            removed_labels: Arc::new(Mutex::new(vec![])),
            issue_comments: Arc::new(Mutex::new(vec![])),
            stored_issue_comments: HashMap::new(),
            update_comment_calls: Arc::new(Mutex::new(vec![])),
            fail_search_for_label: None,
            fail_remove_label_for_pr: None,
            fail_comment_for_pr: None,
            fail_list_labels_for_pr: None,
            commits_between: vec![],
            commit_prs: HashMap::new(),
            fail_list_prs_for_commit: None,
            get_commits_between_calls: Arc::new(Mutex::new(vec![])),
            list_prs_for_commit_calls: Arc::new(Mutex::new(vec![])),
            call_log: Arc::new(Mutex::new(vec![])),
            bot_login: None,
            bot_login_error: false,
            bot_login_calls: Arc::new(Mutex::new(0)),
            delete_branch_calls: Arc::new(Mutex::new(vec![])),
        }
    }

    /// Customise the bot login returned by `get_app_bot_login`.
    fn with_bot_login(mut self, login: &str) -> Self {
        self.bot_login = Some(login.to_string());
        self
    }

    /// Make `get_app_bot_login` fail.
    fn with_bot_login_error(mut self) -> Self {
        self.bot_login_error = true;
        self
    }

    async fn bot_login_calls(&self) -> u32 {
        *self.bot_login_calls.lock().await
    }

    async fn delete_branch_calls(&self) -> Vec<String> {
        self.delete_branch_calls.lock().await.clone()
    }

    fn with_tags(mut self, tags: Vec<GitTag>) -> Self {
        self.tags = tags;
        self
    }

    fn with_existing_prs(mut self, prs: Vec<PullRequest>) -> Self {
        self.existing_prs = prs;
        self
    }

    fn with_pr_labels(mut self, pr_number: u64, labels: Vec<Label>) -> Self {
        self.pr_labels.insert(pr_number, labels);
        self
    }

    fn with_search_results(mut self, prs: Vec<PullRequest>) -> Self {
        self.search_results = prs;
        self
    }

    /// Pre-seed `list_issue_comments` for a specific issue/PR number.
    fn with_stored_issue_comments(
        mut self,
        issue_number: u64,
        comments: Vec<crate::traits::github_operations::IssueComment>,
    ) -> Self {
        self.stored_issue_comments.insert(issue_number, comments);
        self
    }

    /// Make `search_pull_requests` return an error when the query contains
    /// the specified label name.  Other searches succeed normally.
    fn with_fail_search_for_label(mut self, label: impl Into<String>) -> Self {
        self.fail_search_for_label = Some(label.into());
        self
    }

    /// Make `remove_label` return a network error for the specified PR number.
    fn with_fail_remove_label_for_pr(mut self, pr_number: u64) -> Self {
        self.fail_remove_label_for_pr = Some(pr_number);
        self
    }

    /// Make `create_issue_comment` return a network error for the specified PR
    /// / issue number.
    fn with_fail_comment_for_pr(mut self, pr_number: u64) -> Self {
        self.fail_comment_for_pr = Some(pr_number);
        self
    }

    /// Make `list_pr_labels` return a `CoreError::GitHub` for the specified PR
    /// / issue number.
    fn with_fail_list_labels_for_pr(mut self, pr_number: u64) -> Self {
        self.fail_list_labels_for_pr = Some(pr_number);
        self
    }

    /// Pre-seed the commits returned by `get_commits_between` (task #211).
    fn with_commits_between(mut self, commits: Vec<GitCommit>) -> Self {
        self.commits_between = commits;
        self
    }

    /// Associate a commit SHA with the pull request(s) `list_pull_requests_for_commit`
    /// should return for it (task #211).
    fn with_commit_prs(mut self, sha: impl Into<String>, prs: Vec<PullRequest>) -> Self {
        self.commit_prs.insert(sha.into(), prs);
        self
    }

    /// Make `list_pull_requests_for_commit` return a `CoreError::GitHub` for
    /// the specified commit SHA only.
    fn with_fail_list_prs_for_commit(mut self, sha: impl Into<String>) -> Self {
        self.fail_list_prs_for_commit = Some(sha.into());
        self
    }

    /// Every `draft` flag passed to `create_pull_request`, in call order.
    async fn created_pr_drafts(&self) -> Vec<bool> {
        self.created_pr_drafts.lock().await.clone()
    }

    /// Every `Release` produced by `create_release`, in call order.
    async fn created_releases(&self) -> Vec<Release> {
        self.created_releases.lock().await.clone()
    }

    /// Every `(base, head)` pair passed to `get_commits_between`, in call order.
    async fn get_commits_between_calls(&self) -> Vec<(String, String)> {
        self.get_commits_between_calls.lock().await.clone()
    }

    /// Every commit SHA passed to `list_pull_requests_for_commit`, in call order.
    async fn list_prs_for_commit_calls(&self) -> Vec<String> {
        self.list_prs_for_commit_calls.lock().await.clone()
    }

    /// The call-order log of `list_tags` / `create_tag` / `create_release`
    /// invocations (task #211 Fix D ordering requirement).
    async fn call_log(&self) -> Vec<&'static str> {
        self.call_log.lock().await.clone()
    }
}

#[async_trait]
impl GitOperations for TestGitHubForLib {
    async fn get_commits_between(
        &self,
        _owner: &str,
        _repo: &str,
        base: &str,
        head: &str,
        _options: GetCommitsOptions,
    ) -> CoreResult<Vec<GitCommit>> {
        self.get_commits_between_calls
            .lock()
            .await
            .push((base.to_string(), head.to_string()));
        Ok(self.commits_between.clone())
    }

    async fn get_commit(&self, _owner: &str, _repo: &str, sha: &str) -> CoreResult<GitCommit> {
        Ok(make_git_commit(sha))
    }

    async fn list_tags(
        &self,
        _owner: &str,
        _repo: &str,
        _options: ListTagsOptions,
    ) -> CoreResult<Vec<GitTag>> {
        self.call_log.lock().await.push("list_tags");
        Ok(self.tags.clone())
    }

    async fn get_tag(&self, _owner: &str, _repo: &str, _tag_name: &str) -> CoreResult<GitTag> {
        Err(CoreError::not_found("tag"))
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
        Ok(make_git_commit("head000000000000000000000000000000000000"))
    }

    async fn get_repository_info(&self, owner: &str, repo: &str) -> CoreResult<GitRepository> {
        Ok(GitRepository {
            name: repo.to_string(),
            owner: owner.to_string(),
            full_name: format!("{owner}/{repo}"),
            default_branch: "main".into(),
            clone_url: format!("https://github.com/{owner}/{repo}"),
            ssh_url: format!("git@github.com:{owner}/{repo}.git"),
            private: false,
            description: None,
        })
    }
}

#[async_trait]
impl GitHubOperations for TestGitHubForLib {
    async fn create_pull_request(
        &self,
        _owner: &str,
        _repo: &str,
        params: CreatePullRequestParams,
    ) -> CoreResult<PullRequest> {
        let pr = make_pr(42, &params.head, &params.title);
        self.created_pr_drafts.lock().await.push(params.draft);
        self.created_prs.lock().await.push((
            params.head,
            params.title,
            params.body.unwrap_or_default(),
        ));
        Ok(pr)
    }

    async fn create_release(
        &self,
        _owner: &str,
        _repo: &str,
        params: CreateReleaseParams,
    ) -> CoreResult<Release> {
        self.call_log.lock().await.push("create_release");
        let release = Release {
            id: 1,
            tag_name: params.tag_name,
            target_commitish: params
                .target_commitish
                .unwrap_or_else(|| "main".to_string()),
            name: params.name,
            body: params.body,
            draft: params.draft,
            prerelease: params.prerelease,
            created_at: Utc::now(),
            published_at: if params.draft { None } else { Some(Utc::now()) },
            author: GitUser {
                name: "release-regent[bot]".to_string(),
                email: "release-regent@users.noreply.github.com".to_string(),
                login: Some("release-regent[bot]".to_string()),
            },
        };
        self.created_releases.lock().await.push(release.clone());
        Ok(release)
    }

    async fn create_tag(
        &self,
        _owner: &str,
        _repo: &str,
        tag_name: &str,
        sha: &str,
        _message: Option<String>,
        _tagger: Option<GitUser>,
    ) -> CoreResult<Tag> {
        self.call_log.lock().await.push("create_tag");
        Ok(Tag {
            name: tag_name.to_string(),
            commit_sha: sha.to_string(),
            message: None,
            tagger: None,
            created_at: None,
        })
    }

    async fn get_latest_release(&self, _owner: &str, _repo: &str) -> CoreResult<Option<Release>> {
        Ok(None)
    }

    async fn get_pull_request(
        &self,
        _owner: &str,
        _repo: &str,
        number: u64,
    ) -> CoreResult<PullRequest> {
        self.existing_prs
            .iter()
            .find(|pr| pr.number == number)
            .cloned()
            .ok_or_else(|| CoreError::not_found("PR"))
    }

    async fn get_release_by_tag(
        &self,
        _owner: &str,
        _repo: &str,
        _tag: &str,
    ) -> CoreResult<Release> {
        Err(CoreError::not_found("release"))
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
        state: Option<&str>,
        _head: Option<&str>,
        _base: Option<&str>,
        _per_page: Option<u8>,
        _page: Option<u32>,
    ) -> CoreResult<Vec<PullRequest>> {
        // All seeded test PRs are considered open.  Honour the `state` filter
        // so that callers requesting "closed" (or any other non-open state)
        // receive an empty list rather than a misleading result.
        match state {
            Some(s) if s != "open" => Ok(vec![]),
            _ => Ok(self.existing_prs.clone()),
        }
    }

    async fn search_pull_requests(
        &self,
        _owner: &str,
        _repo: &str,
        query: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        if let Some(ref failing_label) = self.fail_search_for_label {
            if query.contains(failing_label.as_str()) {
                return Err(CoreError::network(format!(
                    "Simulated search_pull_requests failure for label {failing_label}"
                )));
            }
        }
        Ok(self.search_results.clone())
    }

    async fn update_pull_request(
        &self,
        _owner: &str,
        _repo: &str,
        number: u64,
        _title: Option<String>,
        _body: Option<String>,
        _state: Option<String>,
    ) -> CoreResult<PullRequest> {
        self.existing_prs
            .iter()
            .find(|pr| pr.number == number)
            .cloned()
            .ok_or_else(|| CoreError::not_found("PR"))
    }

    async fn update_release(
        &self,
        _owner: &str,
        _repo: &str,
        _release_id: u64,
        _params: UpdateReleaseParams,
    ) -> CoreResult<Release> {
        Err(CoreError::not_found("release"))
    }

    async fn create_branch(
        &self,
        _owner: &str,
        _repo: &str,
        branch_name: &str,
        _sha: &str,
    ) -> CoreResult<()> {
        self.create_branch_calls
            .lock()
            .await
            .push(branch_name.to_string());
        Ok(())
    }

    async fn delete_branch(&self, _owner: &str, _repo: &str, branch_name: &str) -> CoreResult<()> {
        self.delete_branch_calls
            .lock()
            .await
            .push(branch_name.to_string());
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
        if self.fail_comment_for_pr == Some(issue_number) {
            return Err(CoreError::network(format!(
                "Simulated create_issue_comment failure for PR #{issue_number}"
            )));
        }
        self.issue_comments
            .lock()
            .await
            .push((issue_number, body.to_string()));
        Ok(())
    }

    async fn get_collaborator_permission(
        &self,
        _owner: &str,
        _repo: &str,
        _username: &str,
    ) -> CoreResult<crate::traits::github_operations::CollaboratorPermission> {
        Ok(crate::traits::github_operations::CollaboratorPermission::Write)
    }

    async fn add_labels(
        &self,
        _owner: &str,
        _repo: &str,
        _issue_number: u64,
        _labels: &[&str],
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn remove_label(
        &self,
        _owner: &str,
        _repo: &str,
        issue_number: u64,
        label_name: &str,
    ) -> CoreResult<()> {
        if self.fail_remove_label_for_pr == Some(issue_number) {
            return Err(CoreError::network(format!(
                "Simulated remove_label failure for PR #{issue_number}"
            )));
        }
        self.removed_labels
            .lock()
            .await
            .push((issue_number, label_name.to_string()));
        Ok(())
    }

    async fn list_pr_labels(
        &self,
        _owner: &str,
        _repo: &str,
        issue_number: u64,
    ) -> CoreResult<Vec<crate::traits::github_operations::Label>> {
        if self.fail_list_labels_for_pr == Some(issue_number) {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("Simulated list_pr_labels failure for PR #{issue_number}"),
            )));
        }
        Ok(self
            .pr_labels
            .get(&issue_number)
            .cloned()
            .unwrap_or_default())
    }

    async fn list_pull_requests_for_commit(
        &self,
        _owner: &str,
        _repo: &str,
        commit_sha: &str,
    ) -> CoreResult<Vec<PullRequest>> {
        self.list_prs_for_commit_calls
            .lock()
            .await
            .push(commit_sha.to_string());
        if self.fail_list_prs_for_commit.as_deref() == Some(commit_sha) {
            return Err(CoreError::github(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("Simulated list_pull_requests_for_commit failure for sha {commit_sha}"),
            )));
        }
        Ok(self.commit_prs.get(commit_sha).cloned().unwrap_or_default())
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
        *self.bot_login_calls.lock().await += 1;
        if self.bot_login_error {
            return Err(CoreError::network("bot login lookup failed"));
        }
        Ok(self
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
        issue_number: u64,
    ) -> CoreResult<Vec<crate::traits::github_operations::IssueComment>> {
        Ok(self
            .stored_issue_comments
            .get(&issue_number)
            .cloned()
            .unwrap_or_default())
    }

    async fn update_issue_comment(
        &self,
        _owner: &str,
        _repo: &str,
        comment_id: u64,
        body: &str,
    ) -> CoreResult<()> {
        self.update_comment_calls
            .lock()
            .await
            .push((comment_id, body.to_string()));
        Ok(())
    }

    fn scoped_to(&self, _installation_id: u64) -> Self {
        Self {
            tags: self.tags.clone(),
            existing_prs: self.existing_prs.clone(),
            search_results: self.search_results.clone(),
            pr_labels: self.pr_labels.clone(),
            created_prs: Arc::clone(&self.created_prs),
            created_pr_drafts: Arc::clone(&self.created_pr_drafts),
            created_releases: Arc::clone(&self.created_releases),
            create_branch_calls: Arc::clone(&self.create_branch_calls),
            removed_labels: Arc::clone(&self.removed_labels),
            issue_comments: Arc::clone(&self.issue_comments),
            stored_issue_comments: self.stored_issue_comments.clone(),
            update_comment_calls: Arc::clone(&self.update_comment_calls),
            fail_search_for_label: self.fail_search_for_label.clone(),
            fail_remove_label_for_pr: self.fail_remove_label_for_pr,
            fail_comment_for_pr: self.fail_comment_for_pr,
            fail_list_labels_for_pr: self.fail_list_labels_for_pr,
            commits_between: self.commits_between.clone(),
            commit_prs: self.commit_prs.clone(),
            fail_list_prs_for_commit: self.fail_list_prs_for_commit.clone(),
            get_commits_between_calls: Arc::clone(&self.get_commits_between_calls),
            list_prs_for_commit_calls: Arc::clone(&self.list_prs_for_commit_calls),
            call_log: Arc::clone(&self.call_log),
            bot_login: self.bot_login.clone(),
            bot_login_error: self.bot_login_error,
            bot_login_calls: Arc::clone(&self.bot_login_calls),
            delete_branch_calls: Arc::clone(&self.delete_branch_calls),
        }
    }
}

// ── TestConfigForLib ────────────────────────────────────────────────────────

#[derive(Clone)]
struct TestConfigForLib;

#[async_trait]
impl ConfigurationProvider for TestConfigForLib {
    async fn load_global_config(
        &self,
        _options: LoadOptions,
    ) -> CoreResult<config::ReleaseRegentConfig> {
        Ok(config::ReleaseRegentConfig::default())
    }

    async fn load_repository_config(
        &self,
        _owner: &str,
        _repo: &str,
        _options: LoadOptions,
    ) -> CoreResult<Option<RepositoryConfig>> {
        Ok(None)
    }

    async fn get_merged_config(
        &self,
        _owner: &str,
        _repo: &str,
        _options: LoadOptions,
    ) -> CoreResult<config::ReleaseRegentConfig> {
        Ok(config::ReleaseRegentConfig::default())
    }

    async fn validate_config(
        &self,
        _config: &config::ReleaseRegentConfig,
    ) -> CoreResult<ValidationResult> {
        Ok(ValidationResult {
            is_valid: true,
            errors: vec![],
            warnings: vec![],
        })
    }

    async fn save_config(
        &self,
        _config: &config::ReleaseRegentConfig,
        _owner: Option<&str>,
        _repo: Option<&str>,
        _global: bool,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn list_repository_configs(
        &self,
        _options: LoadOptions,
    ) -> CoreResult<Vec<RepositoryConfig>> {
        Ok(vec![])
    }

    async fn get_config_source(
        &self,
        _owner: Option<&str>,
        _repo: Option<&str>,
    ) -> CoreResult<ConfigurationSource> {
        Ok(ConfigurationSource {
            format: "yaml".into(),
            loaded_at: Utc::now(),
            location: "default".into(),
            source_type: "default".into(),
        })
    }

    async fn reload_config(&self, _owner: Option<&str>, _repo: Option<&str>) -> CoreResult<()> {
        Ok(())
    }

    async fn config_exists(&self, _owner: Option<&str>, _repo: Option<&str>) -> CoreResult<bool> {
        Ok(true)
    }

    fn supported_formats(&self) -> Vec<String> {
        vec!["yaml".into()]
    }

    async fn get_default_config(&self) -> CoreResult<config::ReleaseRegentConfig> {
        Ok(config::ReleaseRegentConfig::default())
    }
}

/// Configurable variant of `TestConfigForLib` — returns a fixed
/// `ReleaseRegentConfig` supplied at construction time.
#[derive(Clone)]
struct TestConfigWith(config::ReleaseRegentConfig);

impl TestConfigWith {
    fn new(cfg: config::ReleaseRegentConfig) -> Self {
        Self(cfg)
    }
}

#[async_trait]
impl ConfigurationProvider for TestConfigWith {
    async fn load_global_config(
        &self,
        _options: LoadOptions,
    ) -> CoreResult<config::ReleaseRegentConfig> {
        Ok(self.0.clone())
    }

    async fn load_repository_config(
        &self,
        _owner: &str,
        _repo: &str,
        _options: LoadOptions,
    ) -> CoreResult<Option<RepositoryConfig>> {
        Ok(None)
    }

    async fn get_merged_config(
        &self,
        _owner: &str,
        _repo: &str,
        _options: LoadOptions,
    ) -> CoreResult<config::ReleaseRegentConfig> {
        Ok(self.0.clone())
    }

    async fn validate_config(
        &self,
        _config: &config::ReleaseRegentConfig,
    ) -> CoreResult<ValidationResult> {
        Ok(ValidationResult {
            is_valid: true,
            errors: vec![],
            warnings: vec![],
        })
    }

    async fn save_config(
        &self,
        _config: &config::ReleaseRegentConfig,
        _owner: Option<&str>,
        _repo: Option<&str>,
        _global: bool,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn list_repository_configs(
        &self,
        _options: LoadOptions,
    ) -> CoreResult<Vec<RepositoryConfig>> {
        Ok(vec![])
    }

    async fn get_config_source(
        &self,
        _owner: Option<&str>,
        _repo: Option<&str>,
    ) -> CoreResult<ConfigurationSource> {
        Ok(ConfigurationSource {
            format: "yaml".into(),
            loaded_at: Utc::now(),
            location: "default".into(),
            source_type: "default".into(),
        })
    }

    async fn reload_config(&self, _owner: Option<&str>, _repo: Option<&str>) -> CoreResult<()> {
        Ok(())
    }

    async fn config_exists(&self, _owner: Option<&str>, _repo: Option<&str>) -> CoreResult<bool> {
        Ok(true)
    }

    fn supported_formats(&self) -> Vec<String> {
        vec!["yaml".into()]
    }

    async fn get_default_config(&self) -> CoreResult<config::ReleaseRegentConfig> {
        Ok(self.0.clone())
    }
}

// ── SpyNotificationSender ─────────────────────────────────────────────────────

use traits::notification_sender::NotificationSender;

/// Local in-process `NotificationSender` double for lib-level handler tests.
///
/// A cross-crate `release_regent_testing::MockNotificationSender` cannot be used
/// here: these tests are `#[path]`-included into the `core` crate, so a type
/// from another crate would be a distinct type at the boxed trait-object
/// boundary. This double records webhook and Slack deliveries so tests can
/// prove a dispatch happened, and can be configured to fail so tests can prove
/// that a dispatch failure is swallowed by the handler.
#[derive(Default)]
struct SpyNotificationState {
    /// Recorded `send_webhook` calls: `(url, headers, payload)`.
    webhook_calls: Vec<(String, HashMap<String, String>, serde_json::Value)>,
    /// Recorded `send_slack` calls: `(webhook_url, channel, text)`.
    slack_calls: Vec<(String, Option<String>, String)>,
    /// When `true`, every send returns `CoreError::Webhook` instead of recording.
    fail: bool,
}

#[derive(Clone, Default)]
struct SpyNotificationSender {
    state: Arc<Mutex<SpyNotificationState>>,
}

impl SpyNotificationSender {
    /// A recording no-op sender (used by every processor construction site).
    fn new() -> Self {
        Self::default()
    }

    /// A sender whose every delivery fails, to prove failures are swallowed.
    fn failing() -> Self {
        Self {
            state: Arc::new(Mutex::new(SpyNotificationState {
                fail: true,
                ..Default::default()
            })),
        }
    }

    async fn webhook_calls(&self) -> Vec<(String, HashMap<String, String>, serde_json::Value)> {
        self.state.lock().await.webhook_calls.clone()
    }

    async fn slack_calls(&self) -> Vec<(String, Option<String>, String)> {
        self.state.lock().await.slack_calls.clone()
    }
}

#[async_trait]
impl NotificationSender for SpyNotificationSender {
    async fn send_webhook(
        &self,
        url: &str,
        headers: &HashMap<String, String>,
        payload: &serde_json::Value,
    ) -> CoreResult<()> {
        let mut state = self.state.lock().await;
        if state.fail {
            return Err(CoreError::webhook("webhook", "spy failure"));
        }
        state
            .webhook_calls
            .push((url.to_string(), headers.clone(), payload.clone()));
        Ok(())
    }

    async fn send_slack(
        &self,
        webhook_url: &str,
        channel: Option<&str>,
        text: &str,
    ) -> CoreResult<()> {
        let mut state = self.state.lock().await;
        if state.fail {
            return Err(CoreError::webhook("slack", "spy failure"));
        }
        state.slack_calls.push((
            webhook_url.to_string(),
            channel.map(str::to_string),
            text.to_string(),
        ));
        Ok(())
    }
}

// ── TestVersionCalcForLib ───────────────────────────────────────────────────

#[derive(Clone)]
struct TestVersionCalcForLib {
    next_version: SemanticVersion,
    changelog_entries: Vec<ChangelogEntry>,
    version_bump: VersionBump,
    captured_ctx: Arc<Mutex<Option<VersionContext>>>,
}

impl TestVersionCalcForLib {
    fn returning(version: &str) -> Self {
        Self {
            next_version: versioning::VersionCalculator::parse_version(version).unwrap(),
            changelog_entries: vec![],
            version_bump: VersionBump::Minor,
            captured_ctx: Arc::new(Mutex::new(None)),
        }
    }

    fn with_entries(mut self, entries: Vec<ChangelogEntry>) -> Self {
        self.changelog_entries = entries;
        self
    }

    fn with_version_bump(mut self, bump: VersionBump) -> Self {
        self.version_bump = bump;
        self
    }

    async fn last_context(&self) -> Option<VersionContext> {
        self.captured_ctx.lock().await.clone()
    }
}

#[async_trait]
impl VersionCalculator for TestVersionCalcForLib {
    async fn calculate_version(
        &self,
        ctx: VersionContext,
        _strategy: VCalcStrategy,
        _options: CalculationOptions,
    ) -> CoreResult<VersionCalculationResult> {
        *self.captured_ctx.lock().await = Some(ctx.clone());
        // Synthesise CommitAnalysis entries from changelog_entries so that
        // calculate_version_for_merge can build ConventionalCommit items from
        // analyzed_commits (which carry the raw commit_type/message data).
        let analyzed_commits: Vec<CommitAnalysis> = self
            .changelog_entries
            .iter()
            .map(|e| {
                // Construct the full conventional commit message so that
                // calculate_version_for_merge can extract the description
                // correctly (it strips the "type(scope): " prefix).
                let full_message = match &e.scope {
                    Some(s) => format!("{}({}): {}", e.entry_type, s, e.description),
                    None => format!("{}: {}", e.entry_type, e.description),
                };
                CommitAnalysis {
                    author: String::new(),
                    commit_type: Some(e.entry_type.clone()),
                    date: chrono::Utc::now(),
                    is_breaking: e.is_breaking,
                    message: full_message,
                    metadata: std::collections::HashMap::new(),
                    scope: e.scope.clone(),
                    sha: e.commit_sha.clone(),
                    version_bump: VersionBump::None,
                }
            })
            .collect();
        Ok(VersionCalculationResult {
            next_version: self.next_version.clone(),
            current_version: ctx.current_version,
            version_bump: self.version_bump.clone(),
            is_prerelease: false,
            build_metadata: None,
            analyzed_commits,
            changelog_entries: self.changelog_entries.clone(),
            strategy: VCalcStrategy::ConventionalCommits {
                custom_types: HashMap::new(),
                include_prerelease: false,
            },
            metadata: HashMap::new(),
        })
    }

    async fn analyze_commits(
        &self,
        _ctx: VersionContext,
        _strategy: VCalcStrategy,
        _shas: Vec<String>,
    ) -> CoreResult<Vec<CommitAnalysis>> {
        Ok(vec![])
    }

    async fn validate_version(
        &self,
        _ctx: VersionContext,
        _proposed: SemanticVersion,
        _rules: ValidationRules,
    ) -> CoreResult<bool> {
        Ok(true)
    }

    async fn get_version_bump(
        &self,
        _ctx: VersionContext,
        _strategy: VCalcStrategy,
        _analyses: Vec<CommitAnalysis>,
    ) -> CoreResult<VersionBump> {
        Ok(VersionBump::Minor)
    }

    async fn generate_changelog_entries(
        &self,
        _ctx: VersionContext,
        _strategy: VCalcStrategy,
        _analyses: Vec<CommitAnalysis>,
        _version: SemanticVersion,
    ) -> CoreResult<Vec<ChangelogEntry>> {
        Ok(self.changelog_entries.clone())
    }

    async fn preview_calculation(
        &self,
        ctx: VersionContext,
        strategy: VCalcStrategy,
        options: CalculationOptions,
    ) -> CoreResult<VersionCalculationResult> {
        self.calculate_version(ctx, strategy, options).await
    }

    fn supported_strategies(&self) -> HashMap<String, String> {
        HashMap::new()
    }

    fn default_strategy(&self) -> VCalcStrategy {
        VCalcStrategy::ConventionalCommits {
            custom_types: HashMap::new(),
            include_prerelease: false,
        }
    }

    fn parse_conventional_commit(&self, _message: &str) -> CoreResult<Option<CommitAnalysis>> {
        Ok(None)
    }

    fn apply_version_bump(
        &self,
        current_version: SemanticVersion,
        _bump_type: VersionBump,
        _prerelease: Option<String>,
        _build: Option<String>,
    ) -> CoreResult<SemanticVersion> {
        Ok(current_version)
    }

    fn scoped_to(&self, _installation_id: u64) -> Arc<dyn VersionCalculator + Send + Sync> {
        Arc::new(TestVersionCalcForLib {
            next_version: self.next_version.clone(),
            changelog_entries: self.changelog_entries.clone(),
            version_bump: self.version_bump.clone(),
            captured_ctx: Arc::clone(&self.captured_ctx),
        })
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

/// A PR merge event with a valid payload causes a new release PR to be created.
#[tokio::test]
async fn test_handle_merged_pr_creates_release_pr_when_none_exists() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("0.2.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-1".into(),
        correlation_id: "corr-1".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "base": { "ref": "main" },
                "merge_commit_sha": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    assert!(
        matches!(
            result,
            release_orchestrator::OrchestratorResult::Created { .. }
        ),
        "expected Created, got {result:?}"
    );

    let branch_calls = github.create_branch_calls.lock().await;
    assert_eq!(branch_calls.len(), 1);
    assert!(
        branch_calls[0].starts_with("release/v"),
        "branch should start with release/v, got {}",
        branch_calls[0]
    );

    let created_prs = github.created_prs.lock().await;
    assert_eq!(created_prs.len(), 1);
}

/// When the payload is missing both `merge_commit_sha` and `head.sha`, the
/// method returns `CoreError::InvalidInput`.
#[tokio::test]
async fn test_handle_merged_pr_returns_invalid_input_when_sha_missing() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("0.2.0");

    let processor =
        ReleaseRegentProcessor::new(github, config, version_calc, SpyNotificationSender::new());

    let event = ProcessingEvent {
        event_id: "evt-2".into(),
        correlation_id: "corr-2".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        // Payload has no merge_commit_sha or head.sha
        payload: serde_json::json!({ "pull_request": { "base": { "ref": "main" } } }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let err = processor
        .handle_merged_pull_request(&event)
        .await
        .unwrap_err();
    assert!(
        matches!(err, CoreError::InvalidInput { .. }),
        "expected InvalidInput, got {err:?}"
    );
}

/// When base_branch is absent from the payload the repository default_branch
/// is used as the release PR base.
#[tokio::test]
async fn test_handle_merged_pr_uses_default_branch_when_base_ref_absent() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.0.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-3".into(),
        correlation_id: "corr-3".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "trunk".into(), // non-default name
        },
        // No "base.ref" — should fall back to "trunk"
        payload: serde_json::json!({
            "pull_request": {
                "merge_commit_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    assert!(matches!(
        result,
        release_orchestrator::OrchestratorResult::Created { .. }
    ));

    let prs = github.created_prs.lock().await;
    assert_eq!(prs.len(), 1);
}

/// Changelog entries produced by the version calculator are rendered into the
/// PR body.
#[tokio::test]
async fn test_handle_merged_pr_includes_changelog_entries_in_pr_body() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("0.3.0").with_entries(vec![
        ChangelogEntry {
            commit_sha: "a".repeat(40),
            description: "add shiny feature".into(),
            entry_type: "feat".into(),
            is_breaking: false,
            issues: vec![],
            pr_number: None,
            scope: None,
        },
        ChangelogEntry {
            commit_sha: "b".repeat(40),
            description: "fix nasty bug".into(),
            entry_type: "fix".into(),
            is_breaking: false,
            issues: vec![],
            pr_number: None,
            scope: None,
        },
    ]);

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-4".into(),
        correlation_id: "corr-4".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "base": { "ref": "main" },
                "merge_commit_sha": "cccccccccccccccccccccccccccccccccccccccc"
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor.handle_merged_pull_request(&event).await.unwrap();

    let prs = github.created_prs.lock().await;
    assert_eq!(prs.len(), 1);
    let body = &prs[0].2;
    assert!(
        body.contains("add shiny feature"),
        "body missing 'add shiny feature': {body}"
    );
    assert!(
        body.contains("fix nasty bug"),
        "body missing 'fix nasty bug': {body}"
    );
    assert!(
        body.contains(&"a".repeat(40)),
        "body missing commit sha A: {body}"
    );
    assert!(
        body.contains(&"b".repeat(40)),
        "body missing commit sha B: {body}"
    );
    assert!(
        body.contains("### Features"),
        "body should contain '### Features' section header: {body}"
    );
    assert!(
        body.contains("### Bug Fixes"),
        "body should contain '### Bug Fixes' section header: {body}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Bump-override floor tests (task 9.20)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// When the merged feature PR carries an `rr:override-major` label, the
/// calculated version (a minor bump) is raised to a major bump and an audit
/// comment is posted on the resulting release PR.
#[tokio::test]
async fn test_handle_merged_feature_pr_with_override_major_label_applies_floor() {
    // Current released tag: v1.0.0  →  current_version = Some(1.0.0)
    // Version calculator produces 1.1.0 (minor bump).
    // Floor = Major  →  apply_bump_floor(1.0.0, 1.1.0, Major) = 2.0.0
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let override_label = Label {
        id: 1,
        name: "rr:override-major".to_string(),
        color: "ff0000".to_string(),
        description: None,
    };
    // PR #7 is the feature PR being merged; its labels are read at orchestration time.
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_pr_labels(7, vec![override_label]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-floor-1".into(),
        correlation_id: "corr-floor-1".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                // Head branch is NOT a release branch → feature PR path.
                "head": { "ref": "feat/cool-feature" },
                "base": { "ref": "main" },
                "number": 7,
                "merge_commit_sha": "b".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // Release PR must be created at 2.0.0, not 1.1.0.
    match &result {
        release_orchestrator::OrchestratorResult::Created { pr, branch_name } => {
            assert!(
                branch_name.contains("2.0.0"),
                "branch should reference 2.0.0 (floor applied), got: {branch_name}"
            );
            assert!(
                pr.head.ref_name.contains("2.0.0"),
                "PR head branch should reference 2.0.0, got: {}",
                pr.head.ref_name
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // An audit comment should have been posted on the release PR explaining
    // the floor application.
    let comments = github.issue_comments.lock().await;
    assert!(
        !comments.is_empty(),
        "expected at least one audit comment, got none"
    );
    let audit = comments
        .iter()
        .find(|(_, body)| body.contains("Version floor applied"))
        .expect("audit comment about version floor was not posted");
    assert!(
        audit.1.contains("major"),
        "audit comment should mention 'major', got: {}",
        audit.1
    );
    assert!(
        audit.1.contains("2.0.0"),
        "audit comment should mention effective version 2.0.0, got: {}",
        audit.1
    );

    // Fix D (task #211 review follow-up): label removal is now deferred to
    // release-ship time (`process_release_pr_merged`), not performed at
    // feature-PR-merge time. The override label must still be present on the
    // merged feature PR immediately after this call returns.
    let removed = github.removed_labels.lock().await;
    assert!(
        !removed
            .iter()
            .any(|(pr, label)| *pr == 7 && label == "rr:override-major"),
        "rr:override-major must NOT be removed from merged feature PR #7 at \
         merge time — removal is deferred to release-ship time, got: {removed:?}"
    );
}

/// When the merged feature PR has no override labels, the calculated version
/// is used unchanged and no audit comment is posted.
#[tokio::test]
async fn test_handle_merged_feature_pr_without_override_label_uses_calculated_version() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    // No pr_labels configured → list_pr_labels returns [].
    let github = TestGitHubForLib::new_empty().with_tags(vec![tag]);
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-floor-2".into(),
        correlation_id: "corr-floor-2".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/other-feature" },
                "base": { "ref": "main" },
                "number": 8,
                "merge_commit_sha": "c".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // Release PR should be at 1.1.0 (the calculated version, no floor change).
    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("1.1.0"),
                "branch should reference 1.1.0 (no floor), got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // No audit comment should have been posted (no floor was applied).
    let comments = github.issue_comments.lock().await;
    assert!(
        comments
            .iter()
            .all(|(_, body)| !body.contains("Version floor applied")),
        "unexpected audit comment when no floor was applied"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Bump-override historical-scan tests (task #211, scenarios 2 & 4)
//
// When the just-merged feature PR itself carries no `rr:override-*` label,
// `process_feature_pr_merged` must fall back to scanning commits since the
// last release tag, resolving each commit's associated PR(s) via the new
// `GitHubOperations::list_pull_requests_for_commit`, and applying the
// highest override label found among them as the bump-floor — whether an
// open release PR already exists (scenario 2) or was deleted and must be
// recreated (scenario 4).
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Build an `rr:override-*` label by bump-kind name (`"major"`, `"minor"`, or `"patch"`).
fn override_label(kind: &str) -> Label {
    Label {
        id: 1,
        name: format!("rr:override-{kind}"),
        color: "ededed".to_string(),
        description: None,
    }
}

/// Scenario 2: the just-merged PR has no override label of its own, but an
/// earlier PR in the release cycle (found via the commit-history scan) still
/// carries `rr:override-major`. The floor must be honoured even though it
/// did not originate from the PR that triggered this merge event.
#[tokio::test]
async fn test_handle_merged_feature_pr_without_own_label_applies_floor_from_commit_history() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "c".repeat(40);
    // The commit is already on the base branch, so the PR that introduced it
    // must have been merged (Fix A's merged-only filter requires merged_at.is_some()).
    let historical_pr = make_merged_pr(50, "feat/earlier-feature", "feat: earlier feature");

    // The just-merged PR (#60) carries no override label of its own.
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha.clone(), vec![historical_pr.clone()])
        .with_pr_labels(50, vec![override_label("major")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-1".into(),
        correlation_id: "corr-scan-1".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/newer-feature" },
                "base": { "ref": "main" },
                "number": 60,
                "merge_commit_sha": "d".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // apply_bump_floor(1.0.0, 1.1.0, Major) = 2.0.0 — the historical override
    // must still be honoured even though PR #60 itself has no label.
    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("2.0.0"),
                "branch should reference 2.0.0 (floor from history), got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // Stub-killing: the scan must have actually queried commit history and
    // resolved the historical commit's PR, not just skipped straight to the
    // calculated version.
    assert!(
        !github.get_commits_between_calls().await.is_empty(),
        "expected the floor scan to call get_commits_between"
    );
    assert!(
        github
            .list_prs_for_commit_calls()
            .await
            .contains(&historical_sha),
        "expected the floor scan to resolve the historical commit's PR"
    );
}

/// Scenario 2, highest-wins: multiple historical PRs carry different
/// override severities; the highest (`major`) must be the one applied,
/// regardless of how many lower-severity overrides are also present.
#[tokio::test]
async fn test_handle_merged_feature_pr_picks_highest_override_across_multiple_historical_prs() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let sha_patch = "1".repeat(40);
    let sha_minor = "2".repeat(40);
    // Both commits are already on the base branch, so the PRs that
    // introduced them must have been merged (Fix A's merged-only filter).
    let pr_patch = make_merged_pr(30, "feat/patch-work", "fix: small fix");
    let pr_minor = make_merged_pr(40, "feat/minor-work", "feat: medium feature");

    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_commits_between(vec![
            make_git_commit(&sha_patch),
            make_git_commit(&sha_minor),
        ])
        .with_commit_prs(sha_patch, vec![pr_patch.clone()])
        .with_commit_prs(sha_minor, vec![pr_minor.clone()])
        .with_pr_labels(30, vec![override_label("patch")])
        .with_pr_labels(40, vec![override_label("minor")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.0.1");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-2".into(),
        correlation_id: "corr-scan-2".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/newest-feature" },
                "base": { "ref": "main" },
                "number": 61,
                "merge_commit_sha": "e".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // apply_bump_floor(1.0.0, 1.0.1, Minor) = 1.1.0 — minor outranks patch.
    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("1.1.0"),
                "branch should reference 1.1.0 (highest historical floor = minor), \
                 got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }
}

/// When the just-merged PR's own override label is lower-severity than a
/// higher override still outstanding in history, the PR's OWN label still
/// takes priority — the historical scan only runs when the current PR has
/// *no* label of its own. Combining the two would be a plausible but wrong
/// implementation; this test locks in the documented short-circuit behaviour.
#[tokio::test]
async fn test_handle_merged_feature_pr_own_label_takes_priority_over_historical_override() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "3".repeat(40);
    let historical_pr = make_pr(70, "feat/historical", "feat: historical work");

    // Just-merged PR #71 carries rr:override-minor itself.
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_pr_labels(71, vec![override_label("minor")])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha, vec![historical_pr.clone()])
        // History has a HIGHER override (major) — must be ignored because
        // PR #71 already has its own label.
        .with_pr_labels(70, vec![override_label("major")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.0.1");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-3".into(),
        correlation_id: "corr-scan-3".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/own-label-feature" },
                "base": { "ref": "main" },
                "number": 71,
                "merge_commit_sha": "f".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // apply_bump_floor(1.0.0, 1.0.1, Minor) = 1.1.0 — own label (minor) wins,
    // NOT the historical major override.
    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("1.1.0"),
                "own label (minor) must take priority over historical major \
                 override, got: {branch_name}"
            );
            assert!(
                !branch_name.contains("2.0.0"),
                "historical major override must NOT be combined with own \
                 label, got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }
}

/// Scenario 4: the previous release PR was deleted before merging (no open
/// release PR and no search results — `search_for_existing_release_pr`
/// finds nothing), so a *new* release PR must be created. The historical
/// override from a PR merged before the deletion must still be honoured.
#[tokio::test]
async fn test_handle_merged_feature_pr_recreates_release_pr_honoring_historical_override() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "4".repeat(40);
    // Already on the base branch, so must have been merged (Fix A).
    let historical_pr = make_merged_pr(70, "feat/pre-deletion-feature", "feat: pre-deletion work");

    // No existing_prs / search_results configured → simulates a deleted
    // release PR: search_for_existing_release_pr will find none.
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha, vec![historical_pr.clone()])
        .with_pr_labels(70, vec![override_label("major")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.0.1");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-4".into(),
        correlation_id: "corr-scan-4".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/post-deletion-feature" },
                "base": { "ref": "main" },
                "number": 90,
                "merge_commit_sha": "5".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // The release PR must be (re-)created at 2.0.0, honouring the historical
    // major override, via the Created path (confirming recreation, not an
    // update to a now-nonexistent PR).
    match &result {
        release_orchestrator::OrchestratorResult::Created { pr, branch_name } => {
            assert!(
                branch_name.contains("2.0.0"),
                "recreated branch should reference 2.0.0 (historical floor), \
                 got: {branch_name}"
            );
            assert!(
                pr.head.ref_name.contains("2.0.0"),
                "recreated PR head should reference 2.0.0, got: {}",
                pr.head.ref_name
            );
        }
        other => panic!("expected Created (recreation path), got {other:?}"),
    }
}

/// Zero commits in the scan range (e.g. the last release tag's target SHA
/// equals the current HEAD) must resolve to no floor — not an error, not a
/// spurious bump.
#[tokio::test]
async fn test_handle_merged_feature_pr_zero_commits_in_range_uses_calculated_version() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    // commits_between left empty — zero commits in range.
    let github = TestGitHubForLib::new_empty().with_tags(vec![tag]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-5".into(),
        correlation_id: "corr-scan-5".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/no-history-feature" },
                "base": { "ref": "main" },
                "number": 95,
                "merge_commit_sha": "6".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("1.1.0"),
                "expected unchanged calculated version 1.1.0, got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }
}

/// Fix B (task #211 review follow-up): when there is no prior release tag at
/// all (the very first release cycle), the historical-scan fallback must be
/// skipped entirely rather than calling `get_commits_between` with an empty
/// `base` string (which would build an invalid `/compare/...{head}` path
/// against the real GitHub API). The merged PR carries no override label of
/// its own, so without the skip this would normally trigger the fallback scan.
#[tokio::test]
async fn test_handle_merged_feature_pr_skips_historical_scan_when_no_prior_release_tag() {
    let historical_sha = "ff".repeat(20);
    // A commit+PR that WOULD supply a floor if the scan incorrectly ran
    // despite there being no prior release tag.
    let historical_pr = make_pr(120, "feat/would-be-floor", "feat: would be floor");
    let github = TestGitHubForLib::new_empty()
        // No `.with_tags(...)` call — zero tags means current_version is None.
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha, vec![historical_pr.clone()])
        .with_pr_labels(120, vec![override_label("major")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-no-tag".into(),
        correlation_id: "corr-scan-no-tag".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/first-ever-feature" },
                "base": { "ref": "main" },
                "number": 130,
                "merge_commit_sha": "ab".repeat(20)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // The scan must never have run at all.
    assert!(
        github.get_commits_between_calls().await.is_empty(),
        "expected the historical-scan fallback to be skipped entirely when \
         there is no prior release tag, got calls: {:?}",
        github.get_commits_between_calls().await
    );

    // No floor could have been applied; the calculated version (1.1.0) is used.
    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("1.1.0"),
                "expected the unfloored calculated version 1.1.0 (scan \
                 skipped), got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }
}

/// A commit in the scan range that resolves to no associated PR must be
/// skipped gracefully; a later commit's override must still be found.
#[tokio::test]
async fn test_handle_merged_feature_pr_skips_commits_with_no_associated_pr() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let sha_orphan = "7".repeat(40);
    let sha_with_pr = "8".repeat(40);
    // Already on the base branch, so must have been merged (Fix A).
    let pr_with_override = make_merged_pr(80, "feat/with-override", "feat: with override");

    // sha_orphan is in the scan range but has no configured commit_prs entry
    // → list_pull_requests_for_commit returns [] for it.
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_commits_between(vec![
            make_git_commit(&sha_orphan),
            make_git_commit(&sha_with_pr),
        ])
        .with_commit_prs(sha_with_pr, vec![pr_with_override.clone()])
        .with_pr_labels(80, vec![override_label("minor")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.0.1");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-6".into(),
        correlation_id: "corr-scan-6".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/mixed-history-feature" },
                "base": { "ref": "main" },
                "number": 81,
                "merge_commit_sha": "9".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("1.1.0"),
                "expected minor floor from the commit with an associated PR \
                 despite the orphan commit, got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }
}

/// A payload missing `pull_request.number` (so the just-merged PR's own
/// labels cannot be read) must NOT disable the historical scan — the scan
/// only depends on commit history, not on the merged PR's number.
#[tokio::test]
async fn test_handle_merged_feature_pr_scan_still_runs_when_merged_pr_number_is_missing() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "b".repeat(40);
    // Already on the base branch, so must have been merged (Fix A).
    let historical_pr = make_merged_pr(85, "feat/historical-85", "feat: historical 85");

    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha, vec![historical_pr.clone()])
        .with_pr_labels(85, vec![override_label("major")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-7".into(),
        correlation_id: "corr-scan-7".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/no-number-feature" },
                "base": { "ref": "main" },
                // "number" intentionally omitted.
                "merge_commit_sha": "c".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("2.0.0"),
                "expected the historical major override to still apply even \
                 though pull_request.number was missing, got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }
}

/// A transient GitHub API failure resolving a historical commit's PR must
/// propagate as an error, not be silently swallowed — an override floor must
/// never be silently dropped due to an API hiccup.
#[tokio::test]
async fn test_handle_merged_feature_pr_propagates_error_when_historical_pr_lookup_fails() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "d".repeat(40);

    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_fail_list_prs_for_commit(historical_sha);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-8".into(),
        correlation_id: "corr-scan-8".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/error-feature" },
                "base": { "ref": "main" },
                "number": 86,
                "merge_commit_sha": "e".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await;

    assert!(
        result.is_err(),
        "expected Err when the historical-scan PR lookup fails, got: {result:?}"
    );
}

/// A transient GitHub API failure reading a historical commit's associated
/// PR's *labels* (as opposed to failing to resolve the PR itself) must also
/// propagate as an error through the full `process_feature_pr_merged` path,
/// not just through the standalone `resolve_outstanding_override_floor`
/// helper. The existing
/// `test_handle_merged_feature_pr_propagates_error_when_historical_pr_lookup_fails`
/// only exercises the `list_pull_requests_for_commit` failure mode; this
/// test covers the second GitHub call in the same scan
/// (`list_pr_labels`) end-to-end.
#[tokio::test]
async fn test_handle_merged_feature_pr_propagates_error_when_historical_label_lookup_fails() {
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "9".repeat(40);
    // Already on the base branch, so must have been merged (Fix A).
    let historical_pr = make_merged_pr(50, "feat/earlier-feature", "feat: earlier feature");

    // The just-merged PR (#61) carries no override label of its own, so the
    // historical scan runs. The historical PR's own-label check (list_pr_labels
    // for PR #50) is configured to fail — this must propagate, not silently
    // resolve to "no floor".
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha, vec![historical_pr.clone()])
        .with_fail_list_labels_for_pr(50);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-scan-9".into(),
        correlation_id: "corr-scan-9".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/newer-feature" },
                "base": { "ref": "main" },
                "number": 61,
                "merge_commit_sha": "f1".repeat(20)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await;

    assert!(
        result.is_err(),
        "expected Err when the historical-scan label lookup fails, got: {result:?}"
    );
}

/// When a release PR is merged, stale `rr:override-*` labels on open feature
/// PRs are removed and a cleanup comment is posted on each affected PR.
#[tokio::test]
async fn test_handle_merged_release_pr_clears_stale_override_labels_from_open_prs() {
    // Feature PR #99 has a stale rr:override-major label from a previous
    // !release command.  After a release PR is merged, only the labels that
    // actually exist on the PR should be removed, and exactly one cleanup
    // comment should be posted regardless of how many labels are removed.
    let stale_pr = make_pr(99, "feat/stale-feature", "feat: stale work");
    let override_major = Label {
        id: 10,
        name: "rr:override-major".to_string(),
        color: "b60205".to_string(),
        description: None,
    };

    let github = TestGitHubForLib::new_empty()
        // list_pull_requests returns this PR as an open PR.
        .with_existing_prs(vec![stale_pr])
        // list_pr_labels for PR #99 returns only rr:override-major.
        .with_pr_labels(99, vec![override_major]);
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-floor-3".into(),
        correlation_id: "corr-floor-3".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                // Head branch starts with "release/v" → release PR path.
                "head": { "ref": "release/v1.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 100,
                "merge_commit_sha": "d".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // The result must be TaggedRelease — the automator ran, not the orchestrator.
    assert!(
        matches!(
            result,
            release_orchestrator::OrchestratorResult::TaggedRelease
        ),
        "expected TaggedRelease (automator path), got: {result:?}"
    );

    // Only rr:override-major should be removed — not minor or patch, which are
    // not present on PR #99.
    let removed = github.removed_labels.lock().await;
    assert_eq!(
        removed.len(),
        1,
        "expected 1 remove_label call (only for rr:override-major), got: {removed:?}"
    );
    assert_eq!(
        removed[0],
        (99, "rr:override-major".to_string()),
        "removal should target PR #99 / rr:override-major"
    );

    // Exactly one cleanup comment should be posted — not one per label type.
    let comments = github.issue_comments.lock().await;
    let cleanup_comments: Vec<_> = comments
        .iter()
        .filter(|(pr, body)| {
            *pr == 99 && body.contains("cleared because a new release was published")
        })
        .collect();
    assert_eq!(
        cleanup_comments.len(),
        1,
        "expected exactly 1 cleanup comment on PR #99, got: {cleanup_comments:?}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Fix D — defer override-label removal to release-ship time (task #211
// review follow-up: re-architecture).
//
// A merged feature PR's own `rr:override-*` label is no longer removed by
// `process_feature_pr_merged` (see the flipped assertions above). Instead,
// when the release that incorporates it actually ships
// (`process_release_pr_merged`), commits between the *previous* release tag
// and the new release's target commit are scanned; every merged PR among
// them that still carries an `rr:override-*` label has that label removed
// and a cleanup comment posted — reusing the same cleanup-comment wording as
// the existing open-PR cleanup path.
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Scenario 2 (Fix D): a feature PR (#7) merged earlier in the release cycle
/// carrying `rr:override-major` — per Fix D its label was left in place at
/// merge time. When the release PR for that cycle later merges, the
/// release-ship cleanup scan must find PR #7 (via the commit range between
/// the previous release tag and the new release's target commit) and remove
/// its override label, posting a cleanup comment on PR #7.
#[tokio::test]
async fn test_handle_merged_release_pr_removes_override_label_from_previously_merged_feature_pr() {
    let prior_tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "dd11".repeat(10);
    // PR #7 merged earlier in the cycle, still carrying its override label
    // (Fix D: never removed at feature-PR-merge time).
    let merged_feature_pr = make_merged_pr(7, "feat/cool-feature", "feat: cool feature");
    let release_merge_sha = "ee22".repeat(10);

    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![prior_tag])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha, vec![merged_feature_pr.clone()])
        .with_pr_labels(7, vec![override_label("major")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("2.0.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-ship-cleanup-1".into(),
        correlation_id: "corr-ship-cleanup-1".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v2.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 200,
                "merge_commit_sha": release_merge_sha
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();
    assert!(
        matches!(
            result,
            release_orchestrator::OrchestratorResult::TaggedRelease
        ),
        "expected TaggedRelease (automator path), got: {result:?}"
    );

    // The scan must have walked the commit range from the PRE-release tag
    // (v1.0.0) up to the new release's target commit (the merge SHA) — not
    // some other arbitrary range — proving the Coder actually wired
    // `release.target_commitish` through, not a hardcoded/incorrect value.
    let scan_calls = github.get_commits_between_calls().await;
    assert!(
        scan_calls
            .iter()
            .any(|(base, head)| base == "v1.0.0" && head == &release_merge_sha),
        "expected a get_commits_between(\"v1.0.0\", \"{release_merge_sha}\") \
         call during release-ship cleanup, got: {scan_calls:?}"
    );

    // PR #7's override label must now be removed.
    let removed = github.removed_labels.lock().await;
    assert!(
        removed
            .iter()
            .any(|(pr, label)| *pr == 7 && label == "rr:override-major"),
        "expected rr:override-major to be removed from previously-merged PR \
         #7 once the release ships, got: {removed:?}"
    );

    // A cleanup comment (confirming the override was honored because PR #7's
    // commits shipped in this release, not the stale open-PR wording) must
    // be posted on PR #7.
    let comments = github.issue_comments.lock().await;
    let cleanup_comments: Vec<_> = comments
        .iter()
        .filter(|(pr, body)| {
            *pr == 7 && body.contains("commits are included in the release that just shipped")
        })
        .collect();
    assert_eq!(
        cleanup_comments.len(),
        1,
        "expected exactly 1 cleanup comment on previously-merged PR #7, got: {cleanup_comments:?}"
    );
}

/// Round 3 code review follow-up on task #211: `GET
/// /repos/{owner}/{repo}/commits/{sha}/pulls` can return a merged PR whose
/// own base branch is something OTHER than the release's actual target
/// branch (e.g. a maintenance branch) that happens to share a commit SHA
/// with the release branch's history. Such a PR's `rr:override-*` label must
/// NOT be removed by the release-ship cleanup scan — it was never part of
/// this release's floor in the first place, since it was not merged into the
/// branch this release actually ships from.
#[tokio::test]
async fn test_handle_merged_release_pr_does_not_remove_override_label_from_pr_with_wrong_base_branch(
) {
    let prior_tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "dd33".repeat(10);
    // Merged PR that otherwise looks like a legitimate historical
    // override-carrying PR, but whose base branch is `maintenance/v1`, not
    // `main` (the repo's configured release target branch).
    let mut wrong_base_pr = make_merged_pr(8, "feat/other-feature", "feat: other feature");
    wrong_base_pr.base.ref_name = "maintenance/v1".to_string();
    let release_merge_sha = "ee44".repeat(10);

    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![prior_tag])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha, vec![wrong_base_pr.clone()])
        .with_pr_labels(8, vec![override_label("major")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("2.0.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-ship-cleanup-wrong-base".into(),
        correlation_id: "corr-ship-cleanup-wrong-base".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v2.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 201,
                "merge_commit_sha": release_merge_sha
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();
    assert!(
        matches!(
            result,
            release_orchestrator::OrchestratorResult::TaggedRelease
        ),
        "expected TaggedRelease (automator path), got: {result:?}"
    );

    // PR #8's override label must NOT have been removed — it was merged into
    // `maintenance/v1`, not the release's actual target branch `main`.
    let removed = github.removed_labels.lock().await;
    assert!(
        !removed.iter().any(|(pr, _)| *pr == 8),
        "expected rr:override-major to be left alone on PR #8, since it was \
         merged into a branch other than the release's target branch, got: \
         {removed:?}"
    );

    // No cleanup comment should have been posted on PR #8 either.
    let comments = github.issue_comments.lock().await;
    assert!(
        !comments.iter().any(|(pr, _)| *pr == 8),
        "expected no cleanup comment on PR #8, got: {comments:?}"
    );
}

/// Manual-review item (task #211 Fix D ordering requirement):
/// `process_release_pr_merged` must resolve the previous release version
/// (`resolve_current_version`, which calls `list_tags`) BEFORE invoking
/// `ReleaseAutomator::automate` (which calls `create_tag` then
/// `create_release`). If these two calls were reordered, `list_tags` would
/// run *after* the new tag had already been created, so the "previous"
/// version resolved would actually be the just-shipped version — producing
/// an empty/wrong `new_tag..new_tag` scan range instead of
/// `previous_tag..new_release_commit`.
///
/// This is asserted directly via a call-order log on the test double, rather
/// than relying on the scan-range assertion in the sibling test above: the
/// test double's `list_tags` returns a fixed, never-mutated `Vec<GitTag>`
/// (set once via `with_tags`), so asserting on the *scan range* alone cannot
/// distinguish "resolved before automate" from "resolved after automate" —
/// both would observe the same stale `v1.0.0` tag list either way. Only a
/// call-order assertion actually exercises the ordering.
#[tokio::test]
async fn test_handle_merged_release_pr_resolves_previous_version_before_automate() {
    let prior_tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };

    let github = TestGitHubForLib::new_empty().with_tags(vec![prior_tag]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("2.0.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-ship-order-1".into(),
        correlation_id: "corr-ship-order-1".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v2.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 203,
                "merge_commit_sha": "66ff".repeat(10)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();
    assert!(
        matches!(
            result,
            release_orchestrator::OrchestratorResult::TaggedRelease
        ),
        "expected TaggedRelease, got: {result:?}"
    );

    let log = github.call_log().await;
    let list_tags_pos = log.iter().position(|c| *c == "list_tags");
    let create_tag_pos = log.iter().position(|c| *c == "create_tag");
    let create_release_pos = log.iter().position(|c| *c == "create_release");

    assert!(
        list_tags_pos.is_some(),
        "expected at least one list_tags call, got log: {log:?}"
    );
    assert!(
        create_tag_pos.is_some() || create_release_pos.is_some(),
        "expected automate() to call create_tag or create_release, got log: {log:?}"
    );

    if let Some(ct) = create_tag_pos {
        assert!(
            list_tags_pos.unwrap() < ct,
            "expected list_tags (previous-version resolution) to happen \
             BEFORE create_tag (automate's tag creation) — if reordered, the \
             previous-version resolution would observe the newly-created tag \
             instead of the prior one; log: {log:?}"
        );
    }
    if let Some(cr) = create_release_pos {
        assert!(
            list_tags_pos.unwrap() < cr,
            "expected list_tags (previous-version resolution) to happen \
             BEFORE create_release (automate's release creation) — if \
             reordered, the previous-version resolution would observe the \
             newly-created tag instead of the prior one; log: {log:?}"
        );
    }
}

/// Scenario 4 (Fix D): a release ships that incorporates TWO previously
/// merged PRs, each carrying a *different* override label. Both must have
/// their labels removed and both must receive a cleanup comment.
#[tokio::test]
async fn test_handle_merged_release_pr_removes_labels_from_multiple_previously_merged_prs() {
    let prior_tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let sha_a = "11aa".repeat(10);
    let sha_b = "22bb".repeat(10);
    let pr_10 = make_merged_pr(10, "feat/ten", "feat: pr ten");
    let pr_15 = make_merged_pr(15, "feat/fifteen", "feat: pr fifteen");
    let release_merge_sha = "33cc".repeat(10);

    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![prior_tag])
        .with_commits_between(vec![make_git_commit(&sha_a), make_git_commit(&sha_b)])
        .with_commit_prs(sha_a, vec![pr_10.clone()])
        .with_commit_prs(sha_b, vec![pr_15.clone()])
        .with_pr_labels(10, vec![override_label("minor")])
        .with_pr_labels(15, vec![override_label("major")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("2.0.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-ship-cleanup-2".into(),
        correlation_id: "corr-ship-cleanup-2".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v2.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 201,
                "merge_commit_sha": release_merge_sha
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor.handle_merged_pull_request(&event).await.unwrap();

    let removed = github.removed_labels.lock().await;
    assert!(
        removed
            .iter()
            .any(|(pr, label)| *pr == 10 && label == "rr:override-minor"),
        "expected rr:override-minor to be removed from PR #10, got: {removed:?}"
    );
    assert!(
        removed
            .iter()
            .any(|(pr, label)| *pr == 15 && label == "rr:override-major"),
        "expected rr:override-major to be removed from PR #15, got: {removed:?}"
    );

    let comments = github.issue_comments.lock().await;
    let has_cleanup_for = |pr_number: u64| {
        comments.iter().any(|(pr, body)| {
            *pr == pr_number
                && body.contains("commits are included in the release that just shipped")
        })
    };
    assert!(
        has_cleanup_for(10),
        "expected a cleanup comment on PR #10, got: {comments:?}"
    );
    assert!(
        has_cleanup_for(15),
        "expected a cleanup comment on PR #15, got: {comments:?}"
    );
}

/// Scenario 5 (Fix D + Fix B combined): when there is NO prior release tag
/// (the very first release ever), the release-ship merged-PR commit-range
/// scan must be skipped entirely (`get_commits_between` must never be
/// called) — but the existing open-PR cleanup path must still run normally.
/// Seeds commit/PR data that WOULD produce a spurious label removal on PR
/// #200 if the scan incorrectly ran despite having no prior tag to scan from.
#[tokio::test]
async fn test_handle_merged_release_pr_skips_merged_pr_scan_when_no_prior_release_tag() {
    let stale_open_pr = make_pr(99, "feat/stale-feature", "feat: stale work");
    let unrelated_merged_pr = make_merged_pr(200, "feat/unrelated", "feat: unrelated work");
    let historical_sha = "44dd".repeat(10);

    let github = TestGitHubForLib::new_empty()
        // No `.with_tags(...)` call — zero tags means current_version is None.
        .with_existing_prs(vec![stale_open_pr])
        .with_pr_labels(99, vec![override_label("major")])
        // Seeded data for a PR that must NEVER be touched because the
        // merged-PR scan must be skipped entirely when there is no prior tag.
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        .with_commit_prs(historical_sha, vec![unrelated_merged_pr.clone()])
        .with_pr_labels(200, vec![override_label("minor")]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.0.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-ship-cleanup-first-release".into(),
        correlation_id: "corr-ship-cleanup-first-release".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 202,
                "merge_commit_sha": "55ee".repeat(10)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor.handle_merged_pull_request(&event).await.unwrap();

    // The merged-PR commit-range scan must never have run.
    assert!(
        github.get_commits_between_calls().await.is_empty(),
        "expected the release-ship merged-PR scan to be skipped entirely \
         when there is no prior release tag, got calls: {:?}",
        github.get_commits_between_calls().await
    );

    let removed = github.removed_labels.lock().await;
    // The existing open-PR cleanup path must still have run normally.
    assert!(
        removed
            .iter()
            .any(|(pr, label)| *pr == 99 && label == "rr:override-major"),
        "expected the existing open-PR cleanup to still remove rr:override-major \
         from PR #99, got: {removed:?}"
    );
    // PR #200 was never reachable through the (skipped) merged-PR scan and
    // is not in `existing_prs`, so the open-PR cleanup path cannot see it
    // either — it must not have been touched.
    assert!(
        !removed.iter().any(|(pr, _)| *pr == 200),
        "PR #200 must not be touched when the merged-PR scan is skipped, got: {removed:?}"
    );
}

/// Manual-review item (task #211 Fix D error-handling requirement):
/// `clear_override_labels_from_merged_prs_in_range` is documented as
/// best-effort, "never propagates failures" — mirroring its sibling
/// `clear_stale_override_labels_after_release`. When the underlying scan
/// (`collect_merged_prs_with_override_labels`) fails — here because
/// `list_pull_requests_for_commit` errors for the historical commit — the
/// failure must be swallowed (logged as a warning) and the overall
/// `ReleasePrMerged` / `PullRequestMerged` event must still return
/// `Ok(TaggedRelease)`, since the release itself was already created
/// successfully by `automate()` before this best-effort cleanup scan runs.
///
/// The existing error-injection tests for this code path
/// (`test_handle_merged_release_pr_list_labels_failure_for_one_pr_continues`,
/// `..._remove_label_failure_...`, `..._cleanup_comment_failure_...`) all
/// exercise the *open*-PR cleanup path (`clear_stale_override_labels_after_release`
/// via `with_existing_prs`); none of them inject a failure into the *merged*-PR
/// commit-range scan added by Fix D, which is exercised here.
#[tokio::test]
async fn test_handle_merged_release_pr_merged_pr_scan_failure_is_swallowed() {
    let prior_tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let historical_sha = "77aa".repeat(10);

    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![prior_tag])
        .with_commits_between(vec![make_git_commit(&historical_sha)])
        // list_pull_requests_for_commit fails for this sha during the
        // release-ship merged-PR scan.
        .with_fail_list_prs_for_commit(historical_sha);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("2.0.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-ship-scan-fail".into(),
        correlation_id: "corr-ship-scan-fail".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v2.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 204,
                "merge_commit_sha": "88bb".repeat(10)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await;

    assert!(
        result.is_ok(),
        "expected Ok(TaggedRelease) even when the release-ship merged-PR \
         scan fails — the cleanup scan is documented best-effort and must \
         never cause the overall (already-successful) release event to be \
         treated as a failure; got: {result:?}"
    );
    assert!(
        matches!(
            result.unwrap(),
            release_orchestrator::OrchestratorResult::TaggedRelease
        ),
        "expected TaggedRelease despite the merged-PR scan failure"
    );

    // No labels can have been removed via the (failed) merged-PR scan.
    let removed = github.removed_labels.lock().await;
    assert!(
        removed.is_empty(),
        "expected no label removals when the merged-PR scan itself failed, \
         got: {removed:?}"
    );
}

/// After a release PR merges the processor must invoke the release automator
/// (creating a tag + GitHub release) instead of the release orchestrator
/// (which would create a new release branch and PR).
///
/// Regression test for Bug 1: `process_release_pr_merged` was calling
/// `orchestrator.orchestrate()` instead of `ReleaseAutomator::automate()`.
#[tokio::test]
async fn test_merged_release_pr_creates_tag_not_new_release_branch() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.0.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-release-pr".into(),
        correlation_id: "corr-release-pr".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 50,
                "merge_commit_sha": "e".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // The automator path must be taken, not the orchestrator.
    assert!(
        matches!(
            result,
            release_orchestrator::OrchestratorResult::TaggedRelease
        ),
        "expected TaggedRelease (automator created tag), got: {result:?}"
    );

    // No new release PR should have been opened.
    let created_prs = github.created_prs.lock().await;
    assert!(
        created_prs.is_empty(),
        "expected no new PRs to be created (automator, not orchestrator), got: {created_prs:?}"
    );

    // No new branch should have been created.
    let created_branches = github.create_branch_calls.lock().await;
    assert!(
        created_branches.is_empty(),
        "expected no new branches (automator does not create branches), got: {created_branches:?}"
    );
}

/// Open PRs that carry no override labels must not receive a cleanup comment
/// after a release.
///
/// Regression test for Bug 3: `search_pull_requests` with a `label:` qualifier
/// was returning all open PRs (the GitHubClient ignores the qualifier), causing
/// spurious comments on PRs that had no override label.
#[tokio::test]
async fn test_clear_stale_labels_skips_prs_without_override_labels() {
    let pr_no_label = make_pr(77, "feat/clean-pr", "feat: clean work");

    let github = TestGitHubForLib::new_empty()
        // PR #77 is open but has no override labels.
        .with_existing_prs(vec![pr_no_label]);
    // pr_labels map is empty → list_pr_labels returns [] for PR #77.

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("2.0.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-no-labels".into(),
        correlation_id: "corr-no-labels".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v2.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 80,
                "merge_commit_sha": "f".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor.handle_merged_pull_request(&event).await.unwrap();

    // No labels should be removed from PR #77.
    let removed = github.removed_labels.lock().await;
    assert!(
        removed.is_empty(),
        "expected no label removals for a PR with no override labels, got: {removed:?}"
    );

    // No cleanup comment should be posted.
    let comments = github.issue_comments.lock().await;
    let cleanup_comments: Vec<_> = comments
        .iter()
        .filter(|(_, body)| body.contains("cleared because a new release was published"))
        .collect();
    assert!(
        cleanup_comments.is_empty(),
        "expected no cleanup comments for a PR with no override labels, got: {cleanup_comments:?}"
    );
}

/// A PR with multiple override labels must have all of them removed but still
/// receive only a single cleanup comment.
///
/// Regression test for Bug 2: the old per-label loop posted one comment per
/// label type, so a PR with three override labels received three identical
/// comments.
#[tokio::test]
async fn test_clear_stale_labels_posts_one_comment_per_pr_regardless_of_label_count() {
    let multi_label_pr = make_pr(55, "feat/multi-override", "feat: multi-override work");
    let label_major = Label {
        id: 1,
        name: "rr:override-major".to_string(),
        color: "b60205".to_string(),
        description: None,
    };
    let label_minor = Label {
        id: 2,
        name: "rr:override-minor".to_string(),
        color: "0075ca".to_string(),
        description: None,
    };

    let github = TestGitHubForLib::new_empty()
        .with_existing_prs(vec![multi_label_pr])
        .with_pr_labels(55, vec![label_major, label_minor]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("3.0.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-multi-label".into(),
        correlation_id: "corr-multi-label".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v3.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 60,
                "merge_commit_sha": "a".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor.handle_merged_pull_request(&event).await.unwrap();

    // Both override labels must be removed from PR #55.
    let removed = github.removed_labels.lock().await;
    assert_eq!(
        removed.len(),
        2,
        "expected 2 remove_label calls (major + minor), got: {removed:?}"
    );
    let removed_names: Vec<&str> = removed.iter().map(|(_, n)| n.as_str()).collect();
    assert!(
        removed_names.contains(&"rr:override-major"),
        "expected rr:override-major removal"
    );
    assert!(
        removed_names.contains(&"rr:override-minor"),
        "expected rr:override-minor removal"
    );

    // Despite two labels being removed, only one cleanup comment must be posted.
    let comments = github.issue_comments.lock().await;
    let cleanup_comments: Vec<_> = comments
        .iter()
        .filter(|(pr, body)| {
            *pr == 55 && body.contains("cleared because a new release was published")
        })
        .collect();
    assert_eq!(
        cleanup_comments.len(),
        1,
        "expected exactly 1 cleanup comment even with 2 override labels, got: {cleanup_comments:?}"
    );
}

/// When the merged feature PR carries an `rr:override-minor` label, the
/// calculated patch version is raised to the next minor version.
#[tokio::test]
async fn test_handle_merged_feature_pr_with_override_minor_label_applies_floor() {
    // Current released tag: v1.2.3  →  current_version = Some(1.2.3)
    // Version calculator produces 1.2.4 (patch bump).
    // Floor = Minor  →  apply_bump_floor(1.2.3, 1.2.4, Minor) = 1.3.0
    let tag = GitTag {
        name: "v1.2.3".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let override_label = Label {
        id: 2,
        name: "rr:override-minor".to_string(),
        color: "0075ca".to_string(),
        description: None,
    };
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_pr_labels(10, vec![override_label]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.2.4");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-minor-floor".into(),
        correlation_id: "corr-minor-floor".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/minor-feature" },
                "base": { "ref": "main" },
                "number": 10,
                "merge_commit_sha": "e".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // Release PR must be at 1.3.0 (minor floor applied), not 1.2.4.
    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("1.3.0"),
                "branch should reference 1.3.0 (minor floor applied), got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // Fix D (task #211 review follow-up): removal is deferred to
    // release-ship time; rr:override-minor must still be present on PR #10
    // immediately after the merge event is processed.
    let removed = github.removed_labels.lock().await;
    assert!(
        !removed
            .iter()
            .any(|(pr, label)| *pr == 10 && label == "rr:override-minor"),
        "rr:override-minor must NOT be removed from merged PR #10 at merge \
         time — removal is deferred to release-ship time, got: {removed:?}"
    );
}

/// When the merged feature PR has `rr:override-patch` and the calculated version
/// is already a minor bump (which exceeds the patch floor), the calculated version
/// is used unchanged. The label is NOT removed at merge time regardless (Fix D:
/// removal is deferred to release-ship time).
#[tokio::test]
async fn test_handle_merged_feature_pr_with_patch_floor_no_effect_when_calculated_exceeds() {
    // Current released tag: v1.2.3  →  current_version = Some(1.2.3)
    // Version calculator produces 1.3.0 (minor bump).
    // Floor = Patch  →  floor_version = 1.2.4, which is LESS than 1.3.0.
    // Effective = max(1.3.0, 1.2.4) = 1.3.0 (unchanged).
    let tag = GitTag {
        name: "v1.2.3".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let override_label = Label {
        id: 3,
        name: "rr:override-patch".to_string(),
        color: "e4e669".to_string(),
        description: None,
    };
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_pr_labels(11, vec![override_label]);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.3.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-patch-floor".into(),
        correlation_id: "corr-patch-floor".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/patch-feature" },
                "base": { "ref": "main" },
                "number": 11,
                "merge_commit_sha": "f".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await.unwrap();

    // Release PR must be at 1.3.0 (patch floor has no effect on a minor bump).
    match &result {
        release_orchestrator::OrchestratorResult::Created { branch_name, .. } => {
            assert!(
                branch_name.contains("1.3.0"),
                "branch should remain 1.3.0 (patch floor has no effect), got: {branch_name}"
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // No audit comment should be posted because the floor had no effect.
    let comments = github.issue_comments.lock().await;
    assert!(
        comments
            .iter()
            .all(|(_, body)| !body.contains("Version floor applied")),
        "no audit comment should be posted when floor has no effect"
    );

    // Fix D (task #211 review follow-up): even though the floor had no
    // effect, the label must NOT be removed at merge time — removal is
    // deferred to release-ship time regardless of whether the floor changed
    // the effective version.
    let removed = github.removed_labels.lock().await;
    assert!(
        !removed
            .iter()
            .any(|(pr, label)| *pr == 11 && label == "rr:override-patch"),
        "rr:override-patch must NOT be removed from merged PR #11 at merge \
         time — removal is deferred to release-ship time, got: {removed:?}"
    );
}
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// handle_merged_pull_request — release-PR path error tests (spec §9 Minor #5)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// When `list_pr_labels` fails for one open PR, a warning is logged and the
/// cleanup loop continues for the remaining PRs.  The overall event must succeed.
#[tokio::test]
async fn test_handle_merged_release_pr_list_labels_failure_for_one_pr_continues() {
    // PR #99: list_pr_labels will fail → must be skipped.
    // PR #88: has rr:override-minor → must be cleaned up normally.
    let pr_a = make_pr(99, "feat/pr-a", "feat: pr a");
    let pr_b = make_pr(88, "feat/pr-b", "feat: pr b");
    let override_minor = Label {
        id: 20,
        name: "rr:override-minor".to_string(),
        color: "0075ca".to_string(),
        description: None,
    };
    let github = TestGitHubForLib::new_empty()
        .with_existing_prs(vec![pr_a, pr_b])
        .with_pr_labels(88, vec![override_minor])
        .with_fail_list_labels_for_pr(99);

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-label-list-fail".into(),
        correlation_id: "corr-label-list-fail".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.1.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 100,
                "merge_commit_sha": "d".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    // Event must succeed despite the partial failure.
    let result = processor.handle_merged_pull_request(&event).await;
    assert!(
        result.is_ok(),
        "expected Ok when list_pr_labels fails for one PR, got: {result:?}"
    );

    // PR #88 must have been cleaned up normally.
    let removed = github.removed_labels.lock().await;
    assert_eq!(
        removed.len(),
        1,
        "expected 1 removal (rr:override-minor from PR #88), got: {removed:?}"
    );
    assert_eq!(
        removed[0],
        (88, "rr:override-minor".to_string()),
        "removal must target PR #88 / rr:override-minor"
    );
}

/// When `remove_label` fails for one PR, a warning is logged and the cleanup
/// comment for that PR is still attempted.  The overall event must succeed.
#[tokio::test]
async fn test_handle_merged_release_pr_remove_label_failure_still_posts_cleanup_comment() {
    let stale_pr = make_pr(99, "feat/stale-feature", "feat: stale work");
    let override_major = Label {
        id: 11,
        name: "rr:override-major".to_string(),
        color: "b60205".to_string(),
        description: None,
    };
    let github = TestGitHubForLib::new_empty()
        .with_existing_prs(vec![stale_pr])
        .with_pr_labels(99, vec![override_major])
        .with_fail_remove_label_for_pr(99); // remove_label on PR #99 will fail

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-remove-fail".into(),
        correlation_id: "corr-remove-fail".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.1.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 100,
                "merge_commit_sha": "e".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    // Event must succeed despite remove_label failures.
    let result = processor.handle_merged_pull_request(&event).await;
    assert!(
        result.is_ok(),
        "expected Ok when remove_label fails, got: {result:?}"
    );

    // Cleanup comment must still be posted on PR #99 even though remove_label failed.
    let comments = github.issue_comments.lock().await;
    let cleanup_comments: Vec<_> = comments
        .iter()
        .filter(|(pr, body)| {
            *pr == 99 && body.contains("cleared because a new release was published")
        })
        .collect();
    assert!(
        !cleanup_comments.is_empty(),
        "cleanup comment should still be posted even when remove_label fails, got: {comments:?}"
    );
}

/// When posting the cleanup comment fails for a PR, a warning is logged but
/// the cleanup loop continues and the overall event still succeeds.
#[tokio::test]
async fn test_handle_merged_release_pr_cleanup_comment_failure_event_still_succeeds() {
    let stale_pr = make_pr(99, "feat/stale-feature", "feat: stale work");
    let override_patch = Label {
        id: 12,
        name: "rr:override-patch".to_string(),
        color: "e4e669".to_string(),
        description: None,
    };
    let github = TestGitHubForLib::new_empty()
        .with_existing_prs(vec![stale_pr])
        .with_pr_labels(99, vec![override_patch])
        .with_fail_comment_for_pr(99); // comment on PR #99 will fail

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-comment-fail".into(),
        correlation_id: "corr-comment-fail".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.1.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 100,
                "merge_commit_sha": "g".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    // Event must succeed despite comment posting failure.
    let result = processor.handle_merged_pull_request(&event).await;
    assert!(
        result.is_ok(),
        "expected Ok when cleanup comment fails, got: {result:?}"
    );

    // Labels should have been removed even though the comment failed.
    let removed = github.removed_labels.lock().await;
    assert!(
        !removed.is_empty(),
        "labels should still be removed even when comment posting fails, got {removed:?}"
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// handle_merged_pull_request — feature-PR path audit-comment failure (Minor #6)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// When the floor IS applied but posting the audit comment to the release PR
/// fails, a warning is logged and `Ok(orch_result)` is returned.
#[tokio::test]
async fn test_handle_merged_feature_pr_audit_comment_failure_returns_ok() {
    // Current released tag: v1.0.0  →  current_version = Some(1.0.0)
    // Version calculator produces 1.1.0 (minor bump).
    // Floor = Major  →  effective = 2.0.0, so the floor IS applied.
    // The release PR created by the orchestrator gets number 42 (from TestGitHubForLib).
    let tag = GitTag {
        name: "v1.0.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    let override_label = Label {
        id: 1,
        name: "rr:override-major".to_string(),
        color: "ff0000".to_string(),
        description: None,
    };
    // Fail create_issue_comment on the release PR (number 42
    // as returned by create_pull_request in the double).
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_pr_labels(7, vec![override_label])
        .with_fail_comment_for_pr(42); // audit comment on release PR #42 will fail

    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.1.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-audit-fail".into(),
        correlation_id: "corr-audit-fail".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "feat/cool-feature" },
                "base": { "ref": "main" },
                "number": 7,
                "merge_commit_sha": "b".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    // The overall result must be Ok even though the audit comment failed.
    let result = processor.handle_merged_pull_request(&event).await;
    assert!(
        result.is_ok(),
        "expected Ok when audit comment posting fails, got: {result:?}"
    );

    // The release PR must have been created at 2.0.0 (floor applied).
    let created = github.created_prs.lock().await;
    assert_eq!(created.len(), 1, "expected one release PR");
    assert!(
        created[0].0.contains("2.0.0"),
        "release PR branch should reference 2.0.0, got: {}",
        created[0].0
    );

    // No audit comment should be present (it failed).
    let comments = github.issue_comments.lock().await;
    assert!(
        comments
            .iter()
            .all(|(_, b)| !b.contains("Version floor applied")),
        "no floor audit comment should be posted when it fails, got: {comments:?}"
    );
}

/// Regression test for the bug where merging a non-version-bumping PR immediately
/// after a release recreates the just-released release branch.
///
/// Scenario:
///   1. `v0.3.0` release branch is merged → tag `v0.3.0` and GitHub release
///      are created, branch is deleted (handled by `ReleasePrMerged` path).
///   2. A `chore:` PR is merged — no `feat:` or `fix:`, so `VersionBump::None`
///      and the version calculator returns `v0.3.0` (unchanged).
///   3. Without the fix, `process_feature_pr_merged` would call the orchestrator
///      with `v0.3.0`, which would find no open release PR and create a new
///      `release/v0.3.0` branch — resurrecting a version that is already tagged.
///   4. With the fix, the handler detects that `effective_version == current_version`
///      and returns `OrchestratorResult::NoBumpNeeded` without touching GitHub.
#[tokio::test]
async fn test_handle_merged_non_bumping_feature_pr_after_release_does_not_recreate_release_branch()
{
    // Current released tag is v0.3.0.
    let tag = GitTag {
        name: "v0.3.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    // The version calculator returns v0.3.0 with VersionBump::None — the
    // commits in the merged PR are all non-bumping (chore:, docs:, etc.).
    let version_calc =
        TestVersionCalcForLib::returning("0.3.0").with_version_bump(VersionBump::None);
    let github = TestGitHubForLib::new_empty().with_tags(vec![tag]);
    let config = TestConfigForLib;
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-chore-after-release".into(),
        correlation_id: "corr-chore-after-release".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                // Regular feature branch — NOT a release branch.
                "head": { "ref": "chore/update-deps", "sha": "b".repeat(40) },
                "base": { "ref": "main" },
                "number": 99,
                "merge_commit_sha": "c".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor
        .handle_merged_pull_request(&event)
        .await
        .expect("expected Ok for non-bumping PR after release");
    // The guard is version-equality-based: effective_version == current_version
    // triggers NoBumpNeeded regardless of the VersionBump variant.  The
    // VersionBump::None field on the version_calc is incidental.
    assert!(
        matches!(
            result,
            release_orchestrator::OrchestratorResult::NoBumpNeeded
        ),
        "expected NoBumpNeeded but got: {result:?}"
    );

    // No release branch or PR should have been created.
    let created = github.created_prs.lock().await;
    assert!(
        created.is_empty(),
        "release branch must NOT be recreated for an already-released version, \
         but found PRs: {created:?}"
    );
    let branches = github.create_branch_calls.lock().await;
    assert!(
        branches.is_empty(),
        "release branch must NOT be recreated for an already-released version, \
         but found branches: {branches:?}"
    );
}

/// Variant: a non-bumping PR with a `!release patch` override AFTER a release
/// SHOULD create a new release branch for the next patch version.
///
/// The bump-floor must not be suppressed by the `NoBumpNeeded` guard because
/// the floor raises `effective_version` above `current_version`.
#[tokio::test]
async fn test_handle_merged_non_bumping_pr_with_patch_floor_creates_next_patch_release() {
    let tag = GitTag {
        name: "v0.3.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };
    // Calculator returns v0.3.0 with None — no conventional bump from commits.
    let version_calc =
        TestVersionCalcForLib::returning("0.3.0").with_version_bump(VersionBump::None);
    let override_label = Label {
        id: 1,
        name: "rr:override-patch".to_string(),
        color: "00ff00".to_string(),
        description: None,
    };
    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_pr_labels(99, vec![override_label]);
    let config = TestConfigForLib;
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-patch-floor-after-release".into(),
        correlation_id: "corr-patch-floor-after-release".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "chore/bump-floor", "sha": "b".repeat(40) },
                "base": { "ref": "main" },
                "number": 99,
                "merge_commit_sha": "c".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await;
    assert!(
        result.is_ok(),
        "expected Ok when patch floor applied after release, got: {result:?}"
    );

    // The orchestrator must have created a release branch for v0.3.1.
    let created = github.created_prs.lock().await;
    assert_eq!(created.len(), 1, "expected one release PR for v0.3.1");
    assert!(
        created[0].0.contains("0.3.1"),
        "release branch should reference 0.3.1, got: {}",
        created[0].0
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase F — PR status comment end-to-end scenarios
// ─────────────────────────────────────────────────────────────────────────────

fn make_pr_activity_payload(
    pr_number: u64,
    head_sha: &str,
    head_branch: &str,
    author_login: &str,
) -> serde_json::Value {
    serde_json::json!({
        "pull_request": {
            "number": pr_number,
            "head": { "sha": head_sha, "ref": head_branch, "repo": { "full_name": "acme/app" } },
            "user": { "login": "release-regent[bot]" },
            "base": { "repo": { "full_name": "acme/app" } },
            "user": { "login": author_login }
        }
    })
}

fn make_open_pr_with_author(
    number: u64,
    head_branch: &str,
    head_sha: &str,
    author_login: &str,
) -> PullRequest {
    let repo = make_repo();
    PullRequest {
        base: PullRequestBranch {
            ref_name: "main".into(),
            repo: repo.clone(),
            sha: "base000000000000000000000000000000000000".into(),
        },
        body: None,
        created_at: Utc::now(),
        draft: false,
        head: PullRequestBranch {
            ref_name: head_branch.to_string(),
            repo,
            sha: head_sha.to_string(),
        },
        merged_at: None,
        number,
        state: "open".into(),
        title: format!("PR #{number}"),
        updated_at: Utc::now(),
        user: GitUser {
            email: format!("{author_login}@example.com"),
            login: Some(author_login.to_string()),
            name: author_login.to_string(),
        },
    }
}

/// (a) `PullRequestOpened` for a feature branch → status comment created with
/// projected version; `create_issue_comment` called exactly once.
#[tokio::test]
async fn test_feature_pr_opened_creates_status_comment_with_projected_version() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.2.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "f4-a".into(),
        correlation_id: "corr-f4-a".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(42, "abc1234", "feat/my-feature", "dev"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert_eq!(comments.len(), 1, "expected exactly one comment");
    assert_eq!(comments[0].0, 42, "comment must target PR #42");
    assert!(
        comments[0].1.contains("1.2.0"),
        "comment body must contain projected version; got: {}",
        comments[0].1
    );
    assert!(
        comments[0]
            .1
            .contains(pr_status_commenter::PR_STATUS_MARKER),
        "comment must contain the status marker"
    );
}

/// (b) `PullRequestUpdated` for the same feature branch after a comment
/// already exists → `update_issue_comment` called; no duplicate comment.
#[tokio::test]
async fn test_feature_pr_updated_updates_existing_status_comment_in_place() {
    use crate::traits::github_operations::IssueComment;

    let existing_comment = IssueComment {
        id: 99,
        body: format!(
            "{}\nOld projected version: v1.1.0",
            pr_status_commenter::PR_STATUS_MARKER
        ),
        user_login: Some("release-regent[bot]".into()),
    };

    let github =
        TestGitHubForLib::new_empty().with_stored_issue_comments(42, vec![existing_comment]);
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("1.2.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "f4-b".into(),
        correlation_id: "corr-f4-b".into(),
        event_type: EventType::PullRequestUpdated,
        repository: test_repo(),
        payload: make_pr_activity_payload(42, "abc2345", "feat/my-feature", "dev"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    // update_issue_comment must have been called (not create_issue_comment).
    let updates = github.update_comment_calls.lock().await;
    assert_eq!(updates.len(), 1, "expected one update call");
    assert_eq!(updates[0].0, 99, "must update comment id 99");

    // create_issue_comment must NOT have been called.
    let creates = github.issue_comments.lock().await;
    assert!(
        creates.is_empty(),
        "create_issue_comment must not be called when updating"
    );
}

/// (c) After a feature PR merges, open PRs with an existing marker comment
/// are refreshed (max 25).
#[tokio::test]
async fn test_merged_feature_pr_refreshes_open_prs_with_existing_marker() {
    use crate::traits::github_operations::IssueComment;

    // Two open feature PRs, both with an existing marker comment.
    let pr_10 = make_open_pr_with_author(10, "feat/alpha", "sha-alpha", "alice");
    let pr_11 = make_open_pr_with_author(11, "feat/beta", "sha-beta", "bob");

    let marker_comment = IssueComment {
        id: 1,
        body: format!("{}\nOld version", pr_status_commenter::PR_STATUS_MARKER),
        user_login: None,
    };

    let github = TestGitHubForLib::new_empty()
        .with_search_results(vec![pr_10, pr_11])
        .with_stored_issue_comments(10, vec![marker_comment.clone()])
        .with_stored_issue_comments(11, vec![marker_comment]);
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("0.2.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    // Build a merged-PR event
    let event = ProcessingEvent {
        event_id: "f4-c".into(),
        correlation_id: "corr-f4-c".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "number": 5,
                "base": { "ref": "main" },
                "merge_commit_sha": "a".repeat(40),
                "head": { "sha": "a".repeat(40), "ref": "feat/update" }
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    MergedPullRequestHandler::handle_merged_pull_request(&processor, &event)
        .await
        .expect("handle_merged_pull_request should succeed");

    // Both open PRs should have received a refreshed comment (via update since
    // they already had a marker comment).
    let updates = github.update_comment_calls.lock().await;
    assert_eq!(
        updates.len(),
        2,
        "both open PRs with marker comment must be refreshed"
    );
}

/// (d) `PullRequestOpened` for a release branch → status comment shows the
/// release version extracted from the branch name.
#[tokio::test]
async fn test_release_pr_opened_creates_status_comment_with_release_version() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigForLib;
    let version_calc = TestVersionCalcForLib::returning("2.0.0"); // should NOT be used
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "f4-d".into(),
        correlation_id: "corr-f4-d".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(55, "deadbeef", "release/v1.5.0", "release-regent[bot]"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert_eq!(comments.len(), 1, "expected exactly one comment");
    assert_eq!(comments[0].0, 55);
    assert!(
        comments[0].1.contains("1.5.0"),
        "comment must show release version 1.5.0; got: {}",
        comments[0].1
    );
    assert!(
        comments[0].1.contains("release PR"),
        "comment must identify itself as a release PR comment"
    );
}

/// (e) `allow_override: false` → no `### Available commands` section in
/// either feature or release PR status comments.
#[tokio::test]
async fn test_pr_status_comment_omits_commands_when_allow_override_is_false() {
    let mut cfg = config::ReleaseRegentConfig::default();
    cfg.versioning.allow_override = false;

    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(cfg);
    let version_calc = TestVersionCalcForLib::returning("1.1.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    // Feature PR
    let feature_event = ProcessingEvent {
        event_id: "f4-e-feat".into(),
        correlation_id: "corr-f4-e-feat".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(10, "sha1", "feat/x", "user1"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&feature_event)
        .await
        .expect("feature PR activity should succeed");

    // Release PR
    let release_event = ProcessingEvent {
        event_id: "f4-e-rel".into(),
        correlation_id: "corr-f4-e-rel".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(20, "sha2", "release/v1.1.0", "release-regent[bot]"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&release_event)
        .await
        .expect("release PR activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert_eq!(comments.len(), 2);
    for (_, body) in comments.iter() {
        assert!(
            !body.contains("### Available commands"),
            "commands section must be absent when allow_override is false; got: {body}"
        );
    }
}

/// (f) `PullRequestOpened` from a login in `excluded_pr_authors` → no
/// comment posted.
#[tokio::test]
async fn test_feature_pr_from_excluded_author_skips_status_comment() {
    let mut cfg = config::ReleaseRegentConfig::default();
    cfg.versioning
        .excluded_pr_authors
        .push("dependabot[bot]".to_string());

    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(cfg);
    let version_calc = TestVersionCalcForLib::returning("1.0.1");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "f4-f".into(),
        correlation_id: "corr-f4-f".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(77, "sha-bot", "deps/update", "dependabot[bot]"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("excluded author should be handled cleanly");

    // No comment must be posted.
    let comments = github.issue_comments.lock().await;
    assert!(
        comments.is_empty(),
        "no comment must be posted for excluded author"
    );
}

/// (g) Batch refresh after merge: excluded-author PR skipped; normal PR with
/// marker comment is refreshed.
#[tokio::test]
async fn test_batch_refresh_skips_excluded_author_and_refreshes_normal_pr() {
    use crate::traits::github_operations::IssueComment;

    let mut cfg = config::ReleaseRegentConfig::default();
    cfg.versioning
        .excluded_pr_authors
        .push("bot-account".to_string());

    let bot_pr = make_open_pr_with_author(30, "deps/bump", "sha-bot", "bot-account");
    let normal_pr = make_open_pr_with_author(31, "feat/real-feature", "sha-real", "alice");

    let marker_comment = IssueComment {
        id: 50,
        body: format!("{}\nOld version", pr_status_commenter::PR_STATUS_MARKER),
        user_login: None,
    };

    let github = TestGitHubForLib::new_empty()
        .with_search_results(vec![bot_pr, normal_pr])
        // Both PRs have an existing marker comment to ensure the only reason
        // the bot PR is skipped is the excluded-author filter.
        .with_stored_issue_comments(30, vec![marker_comment.clone()])
        .with_stored_issue_comments(31, vec![marker_comment]);
    let config = TestConfigWith::new(cfg);
    let version_calc = TestVersionCalcForLib::returning("0.2.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "f4-g".into(),
        correlation_id: "corr-f4-g".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "number": 7,
                "base": { "ref": "main" },
                "merge_commit_sha": "b".repeat(40),
                "head": { "sha": "b".repeat(40), "ref": "feat/something" }
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    MergedPullRequestHandler::handle_merged_pull_request(&processor, &event)
        .await
        .expect("handle_merged_pull_request should succeed");

    // Only the normal PR (id 31) should be refreshed.
    let updates = github.update_comment_calls.lock().await;
    assert_eq!(updates.len(), 1, "only one PR must be refreshed");
    assert_eq!(updates[0].0, 50, "must update the normal PR's comment");
}

/// (h) When an open release PR exists, the feature PR comment includes the
/// queued-release annotation.  This test guards the wildcard fix: the search
/// query must use "head:release/v*" (prefix match) not "head:release/v"
/// (exact match), otherwise no release branch would ever match the query and
/// `queued_release_version` would always be `None`.
#[tokio::test]
async fn test_feature_pr_opened_with_queued_release_includes_annotation() {
    use crate::pr_status_commenter::PR_STATUS_MARKER;

    // seed an open release PR so search_pull_requests returns it
    let release_pr =
        make_open_pr_with_author(99, "release/v1.3.0", "sha-release", "release-regent[bot]");

    let github = TestGitHubForLib::new_empty().with_search_results(vec![release_pr]);
    let config = TestConfigForLib;
    // version_calc returns 1.3.0 — same as already-queued release
    let version_calc = TestVersionCalcForLib::returning("1.3.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "f4-h".into(),
        correlation_id: "corr-f4-h".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(42, "abc1234", "feat/my-feature", "dev"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert_eq!(comments.len(), 1, "expected exactly one comment");
    let body = &comments[0].1;

    assert!(
        body.contains(PR_STATUS_MARKER),
        "comment must contain the status marker; got: {body}"
    );
    assert!(
        body.contains("1.3.0"),
        "comment must mention the queued release version; got: {body}"
    );
    assert!(
        body.contains("already open"),
        "comment must note the queued release PR is open; got: {body}"
    );
}

/// Regression test: when `version_prefix` is empty and the latest tag has no
/// prefix (e.g. `0.5.0`), the `base_ref` passed to the version calculator must
/// be `"0.5.0"` — not `"v0.5.0"`.
///
/// Before the fix, the code used `format!("v{v}")`, which hardcoded the `v`
/// prefix regardless of configuration, causing GitHub's compare API to return
/// 404 for bare-semver repositories.
#[tokio::test]
async fn test_feature_pr_opened_uses_version_prefix_for_base_ref_when_prefix_is_empty() {
    let tag = GitTag {
        name: "0.5.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };

    let mut cfg = config::ReleaseRegentConfig::default();
    cfg.core.version_prefix = String::new();

    let github = TestGitHubForLib::new_empty().with_tags(vec![tag]);
    let config = TestConfigWith::new(cfg);
    let version_calc = TestVersionCalcForLib::returning("0.6.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc.clone(),
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "prefix-empty-1".into(),
        correlation_id: "corr-prefix-empty-1".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(10, "deadbeef1234", "feat/new-feature", "alice"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let ctx = version_calc
        .last_context()
        .await
        .expect("calculate_version must have been called");

    assert_eq!(
        ctx.base_ref.as_deref(),
        Some("0.5.0"),
        "base_ref must not get a hardcoded 'v' prefix when version_prefix is empty; \
         got {:?}",
        ctx.base_ref
    );
}

/// Regression test: when `version_prefix` is `"v"` the `base_ref` is still
/// constructed correctly as `"v0.5.0"`.
#[tokio::test]
async fn test_feature_pr_opened_uses_version_prefix_for_base_ref_when_prefix_is_v() {
    let tag = GitTag {
        name: "v0.5.0".to_string(),
        target_sha: "b".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };

    let mut cfg = config::ReleaseRegentConfig::default();
    cfg.core.version_prefix = "v".to_string();

    let github = TestGitHubForLib::new_empty().with_tags(vec![tag]);
    let config = TestConfigWith::new(cfg);
    let version_calc = TestVersionCalcForLib::returning("0.6.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc.clone(),
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "prefix-v-1".into(),
        correlation_id: "corr-prefix-v-1".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(11, "deadbeef5678", "feat/another-feature", "bob"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let ctx = version_calc
        .last_context()
        .await
        .expect("calculate_version must have been called");

    assert_eq!(
        ctx.base_ref.as_deref(),
        Some("v0.5.0"),
        "base_ref must include 'v' prefix when version_prefix is 'v'; got {:?}",
        ctx.base_ref
    );
}

/// Regression test: when `version_prefix` is empty and the latest tag has no
/// prefix (e.g. `0.5.0`), the `base_ref` passed to the version calculator
/// during the merged-PR calculation must be `"0.5.0"` — not `"v0.5.0"`.
///
/// Before the fix, `calculate_version_for_merge` used `format!("v{v}")`,
/// which hardcoded the `v` prefix regardless of configuration.
#[tokio::test]
async fn test_merged_pr_uses_version_prefix_for_base_ref_when_prefix_is_empty() {
    let tag = GitTag {
        name: "0.5.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };

    let mut cfg = config::ReleaseRegentConfig::default();
    cfg.core.version_prefix = String::new();

    let github = TestGitHubForLib::new_empty().with_tags(vec![tag]);
    let config = TestConfigWith::new(cfg);
    let version_calc = TestVersionCalcForLib::returning("0.6.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc.clone(),
        SpyNotificationSender::new(),
    );

    // Fire a feature-PR merged event.  Using the pub async fn directly avoids
    // the refresh path so only the merge-calculation context is captured.
    let event = ProcessingEvent {
        event_id: "merged-prefix-empty-1".into(),
        correlation_id: "corr-merged-prefix-empty-1".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "number": 10,
                "base": { "ref": "main" },
                "merge_commit_sha": "b".repeat(40),
                "head": { "sha": "c".repeat(40), "ref": "feat/my-feature" }
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_merged_pull_request(&event)
        .await
        .expect("handle_merged_pull_request should succeed");

    let ctx = version_calc
        .last_context()
        .await
        .expect("calculate_version must have been called");

    assert_eq!(
        ctx.base_ref.as_deref(),
        Some("0.5.0"),
        "base_ref in the merge calculation must not get a hardcoded 'v' prefix \
         when version_prefix is empty; got {:?}",
        ctx.base_ref
    );
}

/// Regression test: when `version_prefix` is empty and the latest tag has no
/// prefix (e.g. `0.5.0`), the `base_ref` passed to the version calculator
/// during the open-PR refresh scan must be `"0.5.0"` — not `"v0.5.0"`.
///
/// Before the fix, `refresh_open_feature_pr_comments` used `format!("v{v}")`,
/// which hardcoded the `v` prefix regardless of configuration.
#[tokio::test]
async fn test_pr_refresh_scan_uses_version_prefix_for_base_ref_when_prefix_is_empty() {
    use crate::traits::github_operations::IssueComment;

    let tag = GitTag {
        name: "0.5.0".to_string(),
        target_sha: "a".repeat(40),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    };

    let mut cfg = config::ReleaseRegentConfig::default();
    cfg.core.version_prefix = String::new();

    // One open feature PR with an existing status marker so the refresh path
    // actually calls calculate_version for it.
    let open_pr = make_open_pr_with_author(20, "feat/some-feature", "sha-feature", "alice");
    let marker_comment = IssueComment {
        id: 1,
        body: format!("{}\nOld version", pr_status_commenter::PR_STATUS_MARKER),
        user_login: None,
    };

    let github = TestGitHubForLib::new_empty()
        .with_tags(vec![tag])
        .with_search_results(vec![open_pr])
        .with_stored_issue_comments(20, vec![marker_comment]);
    let config = TestConfigWith::new(cfg);
    let version_calc = TestVersionCalcForLib::returning("0.6.0");
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc.clone(),
        SpyNotificationSender::new(),
    );

    // Invoke via the trait impl so that try_refresh_feature_pr_status_comments
    // is called after orchestration.  After this, last_context() holds the
    // context from the refresh scan (the final calculate_version call).
    let event = ProcessingEvent {
        event_id: "refresh-prefix-empty-1".into(),
        correlation_id: "corr-refresh-prefix-empty-1".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "number": 5,
                "base": { "ref": "main" },
                "merge_commit_sha": "d".repeat(40),
                "head": { "sha": "e".repeat(40), "ref": "feat/other-feature" }
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    MergedPullRequestHandler::handle_merged_pull_request(&processor, &event)
        .await
        .expect("handle_merged_pull_request should succeed");

    let ctx = version_calc
        .last_context()
        .await
        .expect("calculate_version must have been called during refresh");

    assert_eq!(
        ctx.base_ref.as_deref(),
        Some("0.5.0"),
        "base_ref in the PR refresh scan must not get a hardcoded 'v' prefix \
         when version_prefix is empty; got {:?}",
        ctx.base_ref
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Handler-level notification dispatch tests
//
// These prove the Section-6 wiring: handlers dispatch notifications as a
// best-effort side channel that never changes the primary `CoreResult`.  They
// use a webhook notification strategy so dispatch is observable through the
// `SpyNotificationSender` (the GitHub-issue strategy routes through the GitHub
// operations port instead, not the sender).
// ─────────────────────────────────────────────────────────────────────────────

/// Build a `ReleaseRegentConfig` whose `notifications` section is `n` and all
/// other sections are defaults.
fn config_with_notifications(n: config::NotificationConfig) -> config::ReleaseRegentConfig {
    config::ReleaseRegentConfig {
        notifications: n,
        ..config::ReleaseRegentConfig::default()
    }
}

/// A webhook notification config with the given `enabled` flag.
fn webhook_notifications(enabled: bool) -> config::NotificationConfig {
    config::NotificationConfig {
        enabled,
        strategy: config::NotificationStrategy::Webhook,
        github_issue: None,
        webhook: Some(config::WebhookConfig {
            url: "https://example.com/hooks/rr".to_string(),
            headers: HashMap::new(),
        }),
        slack: None,
    }
}

/// A `ReleasePrMerged` event whose payload drives a successful automation run.
fn release_pr_merged_event() -> ProcessingEvent {
    ProcessingEvent {
        event_id: "evt-release".into(),
        correlation_id: "corr-release".into(),
        event_type: EventType::ReleasePrMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.2.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "repo": { "full_name": "acme/app" } },
                "merge_commit_sha": "a".repeat(40),
                "title": "chore(release): v1.2.0",
                "body": "## Changelog\n\n- Added a feature"
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

/// A `PullRequestMerged` event whose payload is missing the merge SHA, forcing
/// the inherent handler to return `CoreError::InvalidInput`.
fn merged_pr_event_missing_sha() -> ProcessingEvent {
    ProcessingEvent {
        event_id: "evt-bad".into(),
        correlation_id: "corr-bad".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({ "pull_request": { "base": { "ref": "main" } } }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

/// A successful release automation dispatches a `ReleaseCreated` notification.
#[tokio::test]
async fn test_handle_release_pr_merged_success_dispatches_release_created() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(config_with_notifications(webhook_notifications(true)));
    let version_calc = TestVersionCalcForLib::returning("1.2.0");
    let spy = SpyNotificationSender::new();

    let processor = ReleaseRegentProcessor::new(github, config, version_calc, spy.clone());

    let event = release_pr_merged_event();

    MergedPullRequestHandler::handle_release_pr_merged(&processor, &event)
        .await
        .expect("release automation should succeed");

    let calls = spy.webhook_calls().await;
    assert_eq!(
        calls.len(),
        1,
        "exactly one notification should be dispatched"
    );
    assert_eq!(
        calls[0].2.get("event").and_then(serde_json::Value::as_str),
        Some("release_created"),
        "the dispatched event must be a release_created notification"
    );
}

/// When a handler's inner logic fails, a `ProcessingError` notification is
/// dispatched AND the original error is returned unchanged.
#[tokio::test]
async fn test_handle_merged_pull_request_inner_error_dispatches_processing_error_and_returns_err() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(config_with_notifications(webhook_notifications(true)));
    let version_calc = TestVersionCalcForLib::returning("0.2.0");
    let spy = SpyNotificationSender::new();

    let processor = ReleaseRegentProcessor::new(github, config, version_calc, spy.clone());

    let event = merged_pr_event_missing_sha();

    let result = MergedPullRequestHandler::handle_merged_pull_request(&processor, &event).await;

    let err = result.expect_err("handler must return the inner error");
    assert!(
        matches!(err, CoreError::InvalidInput { .. }),
        "the primary error must be preserved; got {err:?}"
    );

    let calls = spy.webhook_calls().await;
    assert_eq!(
        calls.len(),
        1,
        "a processing-error notification should be dispatched"
    );
    assert_eq!(
        calls[0].2.get("event").and_then(serde_json::Value::as_str),
        Some("processing_error"),
        "the dispatched event must be a processing_error notification"
    );
}

/// A failure inside notification dispatch itself is swallowed and does not
/// change the `CoreResult` the handler returns.
#[tokio::test]
async fn test_handle_merged_pull_request_dispatch_failure_is_swallowed() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(config_with_notifications(webhook_notifications(true)));
    let version_calc = TestVersionCalcForLib::returning("0.2.0");
    // This sender fails every delivery.
    let spy = SpyNotificationSender::failing();

    let processor = ReleaseRegentProcessor::new(github, config, version_calc, spy.clone());

    let event = merged_pr_event_missing_sha();

    let result = MergedPullRequestHandler::handle_merged_pull_request(&processor, &event).await;

    let err = result.expect_err("handler must still return the inner error");
    assert!(
        matches!(err, CoreError::InvalidInput { .. }),
        "a dispatch failure must not mask or replace the primary error; got {err:?}"
    );

    // The failing sender records nothing, confirming the swallow path was taken.
    assert!(
        spy.webhook_calls().await.is_empty(),
        "a failing sender records no successful deliveries"
    );
}

/// When notifications are disabled, no dispatch side effects occur.
#[tokio::test]
async fn test_handle_merged_pull_request_disabled_notifications_no_dispatch() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(config_with_notifications(webhook_notifications(false)));
    let version_calc = TestVersionCalcForLib::returning("0.2.0");
    let spy = SpyNotificationSender::new();

    let processor = ReleaseRegentProcessor::new(github, config, version_calc, spy.clone());

    let event = merged_pr_event_missing_sha();

    let result = MergedPullRequestHandler::handle_merged_pull_request(&processor, &event).await;

    assert!(
        result.is_err(),
        "the primary error is still returned regardless of notification config"
    );
    assert!(
        spy.webhook_calls().await.is_empty() && spy.slack_calls().await.is_empty(),
        "disabled notifications must produce no dispatch side effects"
    );
}

/// A `NotificationStrategy::None` is also a no-op even when notifications are
/// marked enabled.
#[tokio::test]
async fn test_handle_merged_pull_request_strategy_none_no_dispatch() {
    let github = TestGitHubForLib::new_empty();
    let none_config = config::NotificationConfig {
        enabled: true,
        strategy: config::NotificationStrategy::None,
        github_issue: None,
        webhook: None,
        slack: None,
    };
    let config = TestConfigWith::new(config_with_notifications(none_config));
    let version_calc = TestVersionCalcForLib::returning("0.2.0");
    let spy = SpyNotificationSender::new();

    let processor = ReleaseRegentProcessor::new(github, config, version_calc, spy.clone());

    let event = merged_pr_event_missing_sha();

    let result = MergedPullRequestHandler::handle_merged_pull_request(&processor, &event).await;

    assert!(result.is_err(), "the primary error is still returned");
    assert!(
        spy.webhook_calls().await.is_empty() && spy.slack_calls().await.is_empty(),
        "the None strategy must produce no dispatch side effects"
    );
}

/// A second missing-SHA `PullRequestMerged` event that differs from
/// [`merged_pr_event_missing_sha`] in every variable field (ids, base branch)
/// but still fails the same way, used to prove the dispatched summary carries
/// no event-specific data.
fn other_merged_pr_event_missing_sha() -> ProcessingEvent {
    ProcessingEvent {
        event_id: "evt-bad-2".into(),
        correlation_id: "corr-bad-2".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({ "pull_request": { "base": { "ref": "develop" } } }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

/// Marker-stability regression: the notification marker hashes `summary`, so the
/// processing-error dispatch summaries MUST be static strings with no embedded
/// variable data. If a summary ever interpolated event-specific data (branch,
/// correlation id, error text), the same recurring failure would produce a new
/// marker each time and the idempotency check would create duplicate issues.
///
/// This drives the same handler twice with two events that differ in every
/// variable field but fail identically, and asserts the dispatched webhook
/// `summary` is byte-for-byte identical and equals the expected fixed literal.
#[tokio::test]
async fn test_processing_error_dispatch_summary_is_stable_across_events() {
    const EXPECTED_SUMMARY: &str = "Release Regent: failed to process merged pull request";

    async fn dispatched_summary(event: &ProcessingEvent) -> String {
        let github = TestGitHubForLib::new_empty();
        let config = TestConfigWith::new(config_with_notifications(webhook_notifications(true)));
        let version_calc = TestVersionCalcForLib::returning("0.2.0");
        let spy = SpyNotificationSender::new();

        let processor = ReleaseRegentProcessor::new(github, config, version_calc, spy.clone());

        let result = MergedPullRequestHandler::handle_merged_pull_request(&processor, event).await;
        assert!(
            result.is_err(),
            "the event must fail to drive error dispatch"
        );

        let calls = spy.webhook_calls().await;
        assert_eq!(
            calls.len(),
            1,
            "exactly one processing-error dispatch expected"
        );
        calls[0]
            .2
            .get("summary")
            .and_then(serde_json::Value::as_str)
            .expect("webhook payload must carry a summary field")
            .to_string()
    }

    let first = dispatched_summary(&merged_pr_event_missing_sha()).await;
    let second = dispatched_summary(&other_merged_pr_event_missing_sha()).await;

    assert_eq!(
        first, EXPECTED_SUMMARY,
        "the processing-error summary must be the fixed literal"
    );
    assert_eq!(
        first, second,
        "the summary must not vary with event-specific data (marker stability)"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// `lib.rs` config-threading regression tests
//
// These prove the `lib.rs` wiring that reads `repo_config.releases.draft`
// and `repo_config.release_pr.draft` and threads them into the
// `release_automator::AutomatorConfig` / `release_orchestrator::OrchestratorConfig`
// construction sites in `lib.rs`.  Unlike the automator/orchestrator unit
// tests (which only prove those config structs honour their own `draft`
// field), these tests drive the real `ReleaseRegentProcessor` handler entry
// points end-to-end so that a regression which silently drops one of the
// `draft: repo_config.*.draft,` lines in `lib.rs` is caught here.
// ─────────────────────────────────────────────────────────────────────────────

/// Build a `ReleaseRegentConfig` whose `releases.draft` is `draft` and all
/// other sections are defaults.
fn config_with_releases_draft(draft: bool) -> config::ReleaseRegentConfig {
    config::ReleaseRegentConfig {
        releases: config::ReleasesConfig {
            draft,
            ..config::ReleasesConfig::default()
        },
        ..config::ReleaseRegentConfig::default()
    }
}

/// Build a `ReleaseRegentConfig` whose `release_pr.draft` is `draft` and all
/// other sections are defaults.
fn config_with_release_pr_draft(draft: bool) -> config::ReleaseRegentConfig {
    config::ReleaseRegentConfig {
        release_pr: config::ReleasePrConfig {
            draft,
            ..config::ReleasePrConfig::default()
        },
        ..config::ReleaseRegentConfig::default()
    }
}

/// `repo_config.releases.draft` must reach the `Release` created by the
/// release automator when a `ReleasePrMerged` event is handled.
///
/// This exercises the `lib.rs` wiring at `handle_release_pr_merged`, which
/// builds `release_automator::AutomatorConfig { draft: repo_config.releases.draft, .. }`.
/// If that line were dropped (or always set to `false`/`true`), this test
/// would fail.
#[tokio::test]
async fn test_handle_release_pr_merged_threads_releases_draft_config_into_release() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(config_with_releases_draft(true));
    let version_calc = TestVersionCalcForLib::returning("1.2.0");
    let spy = SpyNotificationSender::new();

    let processor = ReleaseRegentProcessor::new(github.clone(), config, version_calc, spy);

    let event = release_pr_merged_event();

    MergedPullRequestHandler::handle_release_pr_merged(&processor, &event)
        .await
        .expect("release automation should succeed");

    let releases = github.created_releases().await;
    assert_eq!(
        releases.len(),
        1,
        "exactly one release should have been created"
    );
    assert!(
        releases[0].draft,
        "releases.draft = true in the merged config must thread through to \
         the created Release; got draft = {}",
        releases[0].draft
    );
}

/// `repo_config.release_pr.draft` must reach the `CreatePullRequestParams`
/// used by the orchestrator when a feature `PullRequestMerged` event with no
/// existing open release PR is handled.
///
/// This exercises the `lib.rs` wiring inside
/// `ReleaseRegentProcessor::handle_merged_pull_request`, which builds
/// `release_orchestrator::OrchestratorConfig { draft: repo_config.release_pr.draft, .. }`.
/// If that line were dropped (or always set to `false`/`true`), this test
/// would fail.
#[tokio::test]
async fn test_handle_merged_pull_request_threads_release_pr_draft_config_into_pr() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(config_with_release_pr_draft(true));
    let version_calc = TestVersionCalcForLib::returning("0.2.0");
    let spy = SpyNotificationSender::new();

    let processor = ReleaseRegentProcessor::new(github.clone(), config, version_calc, spy);

    let event = ProcessingEvent {
        event_id: "evt-release-pr-draft".into(),
        correlation_id: "corr-release-pr-draft".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "base": { "ref": "main" },
                "merge_commit_sha": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    MergedPullRequestHandler::handle_merged_pull_request(&processor, &event)
        .await
        .expect("handle_merged_pull_request should succeed");

    assert_eq!(
        github.created_pr_drafts().await,
        vec![true],
        "release_pr.draft = true in the merged config must thread through to \
         the created release PR"
    );
}

/// `repo_config.releases.draft` must reach the `Release` created by the
/// release automator when a release PR merge arrives as a `PullRequestMerged`
/// event whose head branch matches the release prefix — the second, distinct
/// `AutomatorConfig` construction site in `lib.rs` (inside
/// `process_release_pr_merged`), not the one covered by
/// `test_handle_release_pr_merged_threads_releases_draft_config_into_release`
/// (which only exercises the dedicated `ReleasePrMerged` event type).
///
/// If the `draft: repo_config.releases.draft,` line in `process_release_pr_merged`
/// were dropped, this test would fail.
#[tokio::test]
async fn test_merged_release_pr_via_pull_request_merged_threads_releases_draft_config() {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(config_with_releases_draft(true));
    let version_calc = TestVersionCalcForLib::returning("1.0.0");

    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        config,
        version_calc,
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-release-pr-via-merge".into(),
        correlation_id: "corr-release-pr-via-merge".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 51,
                "merge_commit_sha": "f".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor
        .handle_merged_pull_request(&event)
        .await
        .expect("release automation via PullRequestMerged routing should succeed");
    assert!(
        matches!(
            result,
            release_orchestrator::OrchestratorResult::TaggedRelease
        ),
        "expected TaggedRelease (automator path), got: {result:?}"
    );

    let releases = github.created_releases().await;
    assert_eq!(
        releases.len(),
        1,
        "exactly one release should have been created"
    );
    assert!(
        releases[0].draft,
        "releases.draft = true in the merged config must thread through to \
         the created Release even when the release PR merge arrives as a \
         PullRequestMerged event; got draft = {}",
        releases[0].draft
    );
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// build_override_cleanup_comment / build_override_consumed_comment —
// direct unit tests (mutation-audit kill tests, task #211 remediation audit)
//
// All prior coverage of these two message-builder functions was indirect,
// via full `handle_merged_pull_request` integration tests that only assert
// a substring common to BOTH the singular and plural branches (e.g.
// "commits are included in the release that just shipped" appears in both
// `build_override_consumed_comment`'s singular and plural wording). This
// let a `removed_labels.len() == 1` → `!= 1` mutation survive: the branch
// selection flips, but the common substring assertion still passes because
// the substring is present in both branches' text. These tests assert the
// exact rendered string for both the single-label and multi-label cases so
// that a flipped branch-selection condition produces a visible mismatch.
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[test]
fn test_build_override_cleanup_comment_single_label_uses_singular_wording() {
    let body = build_override_cleanup_comment(&["rr:override-major".to_string()]);
    assert_eq!(
        body,
        "ℹ️ **Release Regent**: The `!release major` override on \
         this PR has been cleared because a new release was published \
         before this PR merged. If the work in this PR still warrants \
         a minimum bump for the next release, please re-post your \
         `!release` command."
    );
}

#[test]
fn test_build_override_cleanup_comment_multiple_labels_uses_plural_wording() {
    let body = build_override_cleanup_comment(&[
        "rr:override-major".to_string(),
        "rr:override-minor".to_string(),
    ]);
    assert_eq!(
        body,
        "ℹ️ **Release Regent**: The `!release major`, `!release minor` overrides on \
         this PR have been cleared because a new release was published \
         before this PR merged. If the work in this PR still warrants \
         a minimum bump for the next release, please re-post your \
         `!release` command."
    );
}

#[test]
fn test_build_override_consumed_comment_single_label_uses_singular_wording() {
    let body = build_override_consumed_comment(&["rr:override-patch".to_string()]);
    assert_eq!(
        body,
        "✅ **Release Regent**: The `!release patch` override on \
         this PR has been applied — this PR's commits are included in \
         the release that just shipped, so the label has been removed."
    );
}

#[test]
fn test_build_override_consumed_comment_multiple_labels_uses_plural_wording() {
    let body = build_override_consumed_comment(&[
        "rr:override-major".to_string(),
        "rr:override-minor".to_string(),
    ]);
    assert_eq!(
        body,
        "✅ **Release Regent**: The `!release major`, `!release minor` overrides on \
         this PR have been applied — this PR's commits are included in \
         the release that just shipped, so the labels have been removed."
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Fork-origin PRs with a release-pattern head ref are not release PRs (#222)
// ─────────────────────────────────────────────────────────────────────────────

/// A fork PR on `release/v1.5.0` opened against the repository must receive the
/// feature-PR status comment (projected next version), never the release-PR one.
#[tokio::test]
async fn test_fork_pr_with_release_branch_is_treated_as_feature_pr_in_status_comment() {
    let github = TestGitHubForLib::new_empty();
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        TestConfigForLib,
        TestVersionCalcForLib::returning("2.0.0"),
        SpyNotificationSender::new(),
    );

    let mut payload = make_pr_activity_payload(56, "deadbeef", "release/v1.5.0", "someone");
    payload["pull_request"]["head"]["repo"] =
        serde_json::json!({ "full_name": "attacker/app", "fork": true });

    let event = ProcessingEvent {
        event_id: "f4-fork".into(),
        correlation_id: "corr-f4-fork".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload,
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert_eq!(comments.len(), 1, "expected exactly one comment");
    assert!(
        !comments[0].1.contains("1.5.0"),
        "fork PR must not be rendered as the release PR for 1.5.0; got: {}",
        comments[0].1
    );
}

/// A merged fork PR on `release/v1.0.0` must not enter the release (tagging)
/// path: the automator must not run, so the result is not `TaggedRelease`.
#[tokio::test]
async fn test_merged_fork_pr_with_release_branch_does_not_run_release_automator() {
    let github = TestGitHubForLib::new_empty();
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        TestConfigForLib,
        TestVersionCalcForLib::returning("1.1.0"),
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "evt-fork-merged".into(),
        correlation_id: "corr-fork-merged".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.0.0", "repo": { "full_name": "attacker/app", "fork": true } },
                "user": { "login": "release-regent[bot]" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 100,
                "merge_commit_sha": "d".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let result = processor.handle_merged_pull_request(&event).await;

    assert!(
        !matches!(
            result,
            Ok(release_orchestrator::OrchestratorResult::TaggedRelease)
        ),
        "fork PR must not take the release-tagging path, got: {result:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Fork-origin release-pattern PRs are ignored by open-PR scans (#222)
// ─────────────────────────────────────────────────────────────────────────────

fn make_fork_release_pr(number: u64, head_branch: &str) -> PullRequest {
    let mut pr = make_open_pr_with_author(number, head_branch, "sha-fork", "attacker");
    pr.head.repo.full_name = "attacker/app".into();
    pr.head.repo.owner = "attacker".into();
    pr
}

fn merged_feature_pr_event(event_id: &str) -> ProcessingEvent {
    ProcessingEvent {
        event_id: event_id.into(),
        correlation_id: format!("corr-{event_id}"),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "number": 7,
                "base": { "ref": "main" },
                "merge_commit_sha": "b".repeat(40),
                "head": { "sha": "b".repeat(40), "ref": "feat/something" }
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

/// A fork PR on `release/v9.0.0` returned by the "open release PR" search must
/// not be reported as a queued release in a feature PR's status comment.
#[tokio::test]
async fn test_feature_pr_status_comment_ignores_fork_pr_as_queued_release() {
    let fork_pr = make_fork_release_pr(98, "release/v9.0.0");
    let github = TestGitHubForLib::new_empty().with_search_results(vec![fork_pr]);
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        TestConfigForLib,
        TestVersionCalcForLib::returning("1.3.0"),
        SpyNotificationSender::new(),
    );

    let event = ProcessingEvent {
        event_id: "f4-fork-queued".into(),
        correlation_id: "corr-f4-fork-queued".into(),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload: make_pr_activity_payload(42, "abc1234", "feat/my-feature", "dev"),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert_eq!(comments.len(), 1, "expected exactly one comment");
    assert!(
        !comments[0].1.contains("9.0.0"),
        "fork PR must not be shown as a queued release; got: {}",
        comments[0].1
    );
}

/// After a merge, the batch refresh must not treat a fork PR on `release/v9.0.0`
/// as the queued release when annotating other feature PR comments.
#[tokio::test]
async fn test_batch_refresh_ignores_fork_pr_as_queued_release() {
    use crate::traits::github_operations::IssueComment;

    let fork_pr = make_fork_release_pr(97, "release/v9.0.0");
    let normal_pr = make_open_pr_with_author(31, "feat/real-feature", "sha-real", "alice");
    let marker_comment = IssueComment {
        id: 50,
        body: format!("{}\nOld version", pr_status_commenter::PR_STATUS_MARKER),
        user_login: None,
    };

    let github = TestGitHubForLib::new_empty()
        .with_search_results(vec![fork_pr, normal_pr])
        .with_stored_issue_comments(31, vec![marker_comment]);
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        TestConfigForLib,
        TestVersionCalcForLib::returning("0.2.0"),
        SpyNotificationSender::new(),
    );

    let event = merged_feature_pr_event("f4-fork-batch");
    MergedPullRequestHandler::handle_merged_pull_request(&processor, &event)
        .await
        .expect("handle_merged_pull_request should succeed");

    let updates = github.update_comment_calls.lock().await;
    let normal_update = updates
        .iter()
        .find(|(id, _)| *id == 50)
        .expect("normal PR comment must be refreshed");
    assert!(
        !normal_update.1.contains("9.0.0"),
        "fork PR must not be shown as a queued release; got: {}",
        normal_update.1
    );
}

/// After a merge, a fork PR whose head ref matches the release pattern is an
/// ordinary PR and must be refreshed like any other feature PR.
#[tokio::test]
async fn test_batch_refresh_treats_fork_release_pattern_pr_as_regular_pr() {
    use crate::traits::github_operations::IssueComment;

    let fork_pr = make_fork_release_pr(97, "release/v9.0.0");
    let marker_comment = IssueComment {
        id: 77,
        body: format!("{}\nOld version", pr_status_commenter::PR_STATUS_MARKER),
        user_login: None,
    };

    let github = TestGitHubForLib::new_empty()
        .with_search_results(vec![fork_pr])
        .with_stored_issue_comments(97, vec![marker_comment]);
    let processor = ReleaseRegentProcessor::new(
        github.clone(),
        TestConfigForLib,
        TestVersionCalcForLib::returning("0.2.0"),
        SpyNotificationSender::new(),
    );

    let event = merged_feature_pr_event("f4-fork-cand");
    MergedPullRequestHandler::handle_merged_pull_request(&processor, &event)
        .await
        .expect("handle_merged_pull_request should succeed");

    let updates = github.update_comment_calls.lock().await;
    assert_eq!(
        updates.len(),
        1,
        "fork PR must be refreshed as a regular PR"
    );
    assert_eq!(updates[0].0, 77);
}

// ─────────────────────────────────────────────────────────────────────────────
// handle_release_pr_merged defence in depth: fork payloads (#222)
//
// Convention chosen: `handle_release_pr_merged` returns
// `Err(CoreError::InvalidInput)` (as `ReleaseAutomator::automate` does) and
// performs no GitHub write.
// ─────────────────────────────────────────────────────────────────────────────

fn release_pr_merged_event_with_repos(
    head_repo: serde_json::Value,
    base_repo: serde_json::Value,
) -> ProcessingEvent {
    let mut event = release_pr_merged_event();
    event.payload["pull_request"]["head"]["repo"] = head_repo;
    event.payload["pull_request"]["base"]["repo"] = base_repo;
    event
}

async fn run_release_pr_merged(
    event: &ProcessingEvent,
) -> (CoreResult<()>, TestGitHubForLib, SpyNotificationSender) {
    let github = TestGitHubForLib::new_empty();
    let config = TestConfigWith::new(config_with_notifications(webhook_notifications(true)));
    let version_calc = TestVersionCalcForLib::returning("1.2.0");
    let spy = SpyNotificationSender::new();
    let processor = ReleaseRegentProcessor::new(github.clone(), config, version_calc, spy.clone());
    let result = MergedPullRequestHandler::handle_release_pr_merged(&processor, event).await;
    (result, github, spy)
}

#[tokio::test]
async fn test_handle_release_pr_merged_fork_payload_returns_invalid_input() {
    let event = release_pr_merged_event_with_repos(
        serde_json::json!({ "full_name": "evil/app", "fork": true }),
        serde_json::json!({ "full_name": "acme/app" }),
    );

    let (result, _, _) = run_release_pr_merged(&event).await;

    assert!(
        matches!(result, Err(CoreError::InvalidInput { .. })),
        "got {result:?}"
    );
}

#[tokio::test]
async fn test_handle_release_pr_merged_fork_payload_creates_no_tag_or_release() {
    let event = release_pr_merged_event_with_repos(
        serde_json::json!({ "full_name": "evil/app", "fork": true }),
        serde_json::json!({ "full_name": "acme/app" }),
    );

    let (_, github, _) = run_release_pr_merged(&event).await;

    assert!(github.created_releases().await.is_empty());
    assert!(
        !github.call_log().await.contains(&"create_tag"),
        "no tag may be created for a fork payload"
    );
    assert!(!github.call_log().await.contains(&"create_release"));
}

#[tokio::test]
async fn test_handle_release_pr_merged_fork_payload_dispatches_no_release_created_notification() {
    let event = release_pr_merged_event_with_repos(
        serde_json::json!({ "full_name": "evil/app", "fork": true }),
        serde_json::json!({ "full_name": "acme/app" }),
    );

    let (_, _, spy) = run_release_pr_merged(&event).await;

    let released = spy
        .webhook_calls()
        .await
        .iter()
        .filter(|c| c.2.get("event").and_then(serde_json::Value::as_str) == Some("release_created"))
        .count();
    assert_eq!(released, 0);
}

#[tokio::test]
async fn test_handle_release_pr_merged_null_head_repo_is_rejected_without_release() {
    let event = release_pr_merged_event_with_repos(
        serde_json::Value::Null,
        serde_json::json!({ "full_name": "acme/app" }),
    );

    let (result, github, _) = run_release_pr_merged(&event).await;

    assert!(result.is_err());
    assert!(github.created_releases().await.is_empty());
}

#[tokio::test]
async fn test_handle_release_pr_merged_same_name_different_repo_ids_is_rejected() {
    let event = release_pr_merged_event_with_repos(
        serde_json::json!({ "full_name": "acme/app", "id": 111 }),
        serde_json::json!({ "full_name": "acme/app", "id": 222 }),
    );

    let (result, github, _) = run_release_pr_merged(&event).await;

    assert!(result.is_err());
    assert!(github.created_releases().await.is_empty());
}

#[tokio::test]
async fn test_handle_release_pr_merged_same_repo_payload_with_ids_still_creates_release() {
    let event = release_pr_merged_event_with_repos(
        serde_json::json!({ "full_name": "acme/app", "id": 111 }),
        serde_json::json!({ "full_name": "acme/app", "id": 111 }),
    );

    let (result, github, _) = run_release_pr_merged(&event).await;

    result.expect("same-repo release PR must be automated");
    assert_eq!(github.created_releases().await.len(), 1);
}

// ─────────────────────────────────────────────────────────────────────────────
// Author verification of merged release PRs (#223)
// ─────────────────────────────────────────────────────────────────────────────

fn release_pr_merged_event_by(login: serde_json::Value) -> ProcessingEvent {
    let mut event = release_pr_merged_event();
    event.payload["pull_request"]["user"] = serde_json::json!({ "login": login });
    event
}

fn processor_for(
    github: &TestGitHubForLib,
) -> ReleaseRegentProcessor<TestGitHubForLib, TestConfigForLib, TestVersionCalcForLib> {
    ReleaseRegentProcessor::new(
        github.clone(),
        TestConfigForLib,
        TestVersionCalcForLib::returning("1.2.0"),
        SpyNotificationSender::new(),
    )
}

async fn assert_nothing_published(github: &TestGitHubForLib) {
    let log = github.call_log().await;
    assert!(!log.contains(&"create_tag"), "tag created: {log:?}");
    assert!(!log.contains(&"create_release"), "release created: {log:?}");
    assert!(
        github.created_releases().await.is_empty(),
        "release published"
    );
    assert!(
        github.delete_branch_calls().await.is_empty(),
        "branch deleted"
    );
}

#[tokio::test]
async fn test_handle_release_pr_merged_bot_authored_pr_creates_tag_and_release() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);

    MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("release-regent[bot]")),
    )
    .await
    .expect("bot-authored release PR must be processed");

    let log = github.call_log().await;
    assert!(log.contains(&"create_tag"), "{log:?}");
    assert!(log.contains(&"create_release"), "{log:?}");
    assert_eq!(github.created_releases().await.len(), 1);
    assert_eq!(
        github.delete_branch_calls().await,
        vec!["release/v1.2.0".to_string()]
    );
}

#[tokio::test]
async fn test_handle_release_pr_merged_uses_looked_up_bot_login() {
    let github = TestGitHubForLib::new_empty().with_bot_login("my-regent[bot]");
    let processor = processor_for(&github);

    MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("my-regent[bot]")),
    )
    .await
    .expect("PR authored by the customised bot must be processed");

    assert_eq!(github.created_releases().await.len(), 1);
    assert!(github.bot_login_calls().await >= 1);
}

#[tokio::test]
async fn test_handle_release_pr_merged_default_bot_rejected_when_app_slug_differs() {
    let github = TestGitHubForLib::new_empty().with_bot_login("my-regent[bot]");
    let processor = processor_for(&github);

    let result = MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("release-regent[bot]")),
    )
    .await;

    assert!(
        matches!(result, Err(CoreError::InvalidInput { .. })),
        "{result:?}"
    );
    assert_nothing_published(&github).await;
}

#[tokio::test]
async fn test_handle_release_pr_merged_human_author_is_rejected_with_invalid_input() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);

    let err = MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("octocat")),
    )
    .await
    .unwrap_err();

    assert!(matches!(err, CoreError::InvalidInput { .. }), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("payload"), "{text}");
    assert!(text.contains(AUTHOR_PAYLOAD_REJECTED), "{text}");
}

#[tokio::test]
async fn test_handle_release_pr_merged_rejection_does_not_leak_logins() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);

    let err = MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("attacker-login")),
    )
    .await
    .unwrap_err();

    let text = err.to_string();
    assert!(text.contains(AUTHOR_PAYLOAD_REJECTED), "{text}");
    assert!(!text.contains("attacker-login"), "{text}");
    assert!(!text.contains("release-regent[bot]"), "{text}");
}

#[tokio::test]
async fn test_handle_release_pr_merged_human_author_publishes_nothing() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);

    let _ = MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("octocat")),
    )
    .await;

    assert_nothing_published(&github).await;
}

#[tokio::test]
async fn test_handle_release_pr_merged_lookalike_authors_publish_nothing() {
    for login in [
        "release-regent",
        "release-regent[bot",
        "release-regent[bot]x",
        " release-regent[bot]",
        "release-regent[bot]\n",
    ] {
        let github = TestGitHubForLib::new_empty();
        let processor = processor_for(&github);

        let result = MergedPullRequestHandler::handle_release_pr_merged(
            &processor,
            &release_pr_merged_event_by(serde_json::json!(login)),
        )
        .await;

        assert!(result.is_err(), "{login:?} must be rejected");
        assert_nothing_published(&github).await;
    }
}

#[tokio::test]
async fn test_handle_release_pr_merged_missing_or_malformed_author_fails_closed() {
    for author in [
        None,
        Some(serde_json::json!(null)),
        Some(serde_json::json!({})),
        Some(serde_json::json!({ "login": null })),
        Some(serde_json::json!({ "login": 7 })),
        Some(serde_json::json!({ "login": "" })),
    ] {
        let github = TestGitHubForLib::new_empty();
        let processor = processor_for(&github);
        let mut event = release_pr_merged_event();
        match &author {
            Some(v) => event.payload["pull_request"]["user"] = v.clone(),
            None => {
                event.payload["pull_request"]
                    .as_object_mut()
                    .unwrap()
                    .remove("user");
            }
        }

        let result = MergedPullRequestHandler::handle_release_pr_merged(&processor, &event).await;

        assert!(
            matches!(result, Err(CoreError::InvalidInput { .. })),
            "author {author:?}: {result:?}"
        );
        assert_nothing_published(&github).await;
    }
}

#[tokio::test]
async fn test_handle_release_pr_merged_bot_login_lookup_failure_fails_closed() {
    let github = TestGitHubForLib::new_empty().with_bot_login_error();
    let processor = processor_for(&github);

    let result = MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("release-regent[bot]")),
    )
    .await;

    assert!(result.is_err(), "lookup failure must not allow the release");
    assert_nothing_published(&github).await;
}

#[tokio::test]
async fn test_handle_release_pr_merged_bot_login_lookup_failure_is_not_reported_as_invalid_input() {
    let github = TestGitHubForLib::new_empty().with_bot_login_error();
    let processor = processor_for(&github);

    let err = MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("release-regent[bot]")),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(err, CoreError::Network { .. }),
        "lookup error must be propagated unchanged: {err:?}"
    );
}

#[tokio::test]
async fn test_handle_release_pr_merged_fork_with_wrong_author_publishes_nothing() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);
    let mut event = release_pr_merged_event_by(serde_json::json!("octocat"));
    event.payload["pull_request"]["head"]["repo"] =
        serde_json::json!({ "full_name": "attacker/app", "fork": true });

    let result = MergedPullRequestHandler::handle_release_pr_merged(&processor, &event).await;

    assert!(
        matches!(result, Err(CoreError::InvalidInput { .. })),
        "{result:?}"
    );
    assert_nothing_published(&github).await;
}

#[tokio::test]
async fn test_handle_release_pr_merged_fork_with_bot_author_still_reports_fork_rejection() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);
    let mut event = release_pr_merged_event_by(serde_json::json!("release-regent[bot]"));
    event.payload["pull_request"]["head"]["repo"] =
        serde_json::json!({ "full_name": "attacker/app", "fork": true });

    let err = MergedPullRequestHandler::handle_release_pr_merged(&processor, &event)
        .await
        .unwrap_err();

    assert!(err.to_string().contains(FORK_PAYLOAD_REJECTED), "{err}");
    assert_nothing_published(&github).await;
}

#[tokio::test]
async fn test_handle_release_pr_merged_same_repo_wrong_author_reports_author_text_only() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);

    let err = MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("octocat")),
    )
    .await
    .unwrap_err();

    assert!(!err.to_string().contains(FORK_PAYLOAD_REJECTED), "{err}");
}

#[tokio::test]
async fn test_handle_release_pr_merged_rejection_is_not_sticky_across_events() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);

    let _ = MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("octocat")),
    )
    .await;
    MergedPullRequestHandler::handle_release_pr_merged(
        &processor,
        &release_pr_merged_event_by(serde_json::json!("release-regent[bot]")),
    )
    .await
    .expect("a later legitimate event must still be processed");

    assert_eq!(github.created_releases().await.len(), 1);
}

/// The `PullRequestMerged` route also reaches `ReleaseAutomator::automate` for
/// release branches; a foreign-authored release PR must not be published there
/// either.
#[tokio::test]
async fn test_merged_pull_request_route_foreign_authored_release_pr_publishes_nothing() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_for(&github);
    let event = ProcessingEvent {
        event_id: "evt-author-merged".into(),
        correlation_id: "corr-author-merged".into(),
        event_type: EventType::PullRequestMerged,
        repository: test_repo(),
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v2.0.0", "repo": { "full_name": "acme/app" } },
                "user": { "login": "octocat" },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 301,
                "merge_commit_sha": "e".repeat(40),
                "title": "chore(release): v2.0.0",
                "body": "## Changelog\n\n- evil"
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    };

    let _ = processor.handle_merged_pull_request(&event).await;

    assert_nothing_published(&github).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Release-PR classification requires the App bot author (#223)
//
// Every place that decides "is this a release PR?" (status comment, queued
// release annotation, merged-PR routing, batch refresh) must require the bot
// author in addition to the branch pattern and the same-repository head, fail
// closed when the bot login cannot be resolved, and resolve it at most once per
// classification.
// ─────────────────────────────────────────────────────────────────────────────

fn opened_pr_event(event_id: &str, payload: serde_json::Value) -> ProcessingEvent {
    ProcessingEvent {
        event_id: event_id.into(),
        correlation_id: format!("corr-{event_id}"),
        event_type: EventType::PullRequestOpened,
        repository: test_repo(),
        payload,
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

fn processor_with_calc(
    github: &TestGitHubForLib,
    next: &str,
) -> ReleaseRegentProcessor<TestGitHubForLib, TestConfigForLib, TestVersionCalcForLib> {
    ReleaseRegentProcessor::new(
        github.clone(),
        TestConfigForLib,
        TestVersionCalcForLib::returning(next),
        SpyNotificationSender::new(),
    )
}

/// A human-authored PR on `release/v1.5.0` (same repository) is a feature PR
/// and must get the projected-version comment, not the release-PR comment.
#[tokio::test]
async fn test_human_authored_release_branch_pr_is_treated_as_feature_pr_in_status_comment() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_with_calc(&github, "2.0.0");
    let event = opened_pr_event(
        "a223-human",
        make_pr_activity_payload(56, "deadbeef", "release/v1.5.0", "mallory"),
    );

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert_eq!(comments.len(), 1);
    assert!(
        !comments[0].1.contains("1.5.0"),
        "human PR must not be rendered as release PR 1.5.0; got: {}",
        comments[0].1
    );
}

/// The bot-authored PR on the release branch still gets the release comment.
#[tokio::test]
async fn test_bot_authored_release_branch_pr_gets_release_status_comment() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_with_calc(&github, "2.0.0");
    let event = opened_pr_event(
        "a223-bot",
        make_pr_activity_payload(55, "deadbeef", "release/v1.5.0", "release-regent[bot]"),
    );

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert_eq!(comments.len(), 1);
    assert!(
        comments[0].1.contains("1.5.0"),
        "bot PR must be rendered as release PR 1.5.0; got: {}",
        comments[0].1
    );
}

/// The lookup honours the App's actual bot login, not a hard-coded one.
#[tokio::test]
async fn test_status_comment_classification_uses_looked_up_bot_login() {
    let github = TestGitHubForLib::new_empty().with_bot_login("my-regent[bot]");
    let processor = processor_with_calc(&github, "2.0.0");
    let event = opened_pr_event(
        "a223-custom",
        make_pr_activity_payload(57, "deadbeef", "release/v1.5.0", "my-regent[bot]"),
    );

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert!(comments[0].1.contains("1.5.0"), "got: {}", comments[0].1);
}

/// A lookup failure must fail closed: no comment is posted and the error
/// propagates so the event can be retried.
#[tokio::test]
async fn test_status_comment_fails_closed_when_bot_login_lookup_fails_for_release_branch() {
    let github = TestGitHubForLib::new_empty().with_bot_login_error();
    let processor = processor_with_calc(&github, "2.0.0");
    let event = opened_pr_event(
        "a223-lookup-err",
        make_pr_activity_payload(55, "deadbeef", "release/v1.5.0", "release-regent[bot]"),
    );

    let result = processor.handle_pull_request_activity(&event).await;

    assert!(result.is_err(), "lookup failure must propagate");
    assert!(github.issue_comments.lock().await.is_empty());
}

/// A same-repository release-pattern PR by a human returned by the queued
/// release search must not be reported as a queued release.
#[tokio::test]
async fn test_feature_pr_status_comment_ignores_human_authored_release_pr_as_queued_release() {
    let human_pr = make_open_pr_with_author(96, "release/v9.0.0", "sha-human", "mallory");
    let github = TestGitHubForLib::new_empty().with_search_results(vec![human_pr]);
    let processor = processor_with_calc(&github, "1.3.0");
    let event = opened_pr_event(
        "a223-queued-human",
        make_pr_activity_payload(42, "abc1234", "feat/my-feature", "dev"),
    );

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    let comments = github.issue_comments.lock().await;
    assert!(
        !comments[0].1.contains("9.0.0"),
        "human PR must not be shown as a queued release; got: {}",
        comments[0].1
    );
}

/// Several candidates resolve the bot login exactly once, and a feature PR
/// event with no release-pattern candidates does not look it up at all.
#[tokio::test]
async fn test_feature_pr_status_comment_resolves_bot_login_once_for_queued_search() {
    let prs = vec![
        make_open_pr_with_author(90, "release/v8.0.0", "s1", "release-regent[bot]"),
        make_open_pr_with_author(91, "release/v9.0.0", "s2", "release-regent[bot]"),
        make_open_pr_with_author(92, "release/v7.0.0", "s3", "mallory"),
    ];
    let github = TestGitHubForLib::new_empty().with_search_results(prs);
    let processor = processor_with_calc(&github, "1.3.0");
    let event = opened_pr_event(
        "a223-once",
        make_pr_activity_payload(42, "abc1234", "feat/my-feature", "dev"),
    );

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");

    assert_eq!(github.bot_login_calls().await, 1);
    let comments = github.issue_comments.lock().await;
    assert!(comments[0].1.contains("9.0.0"), "got: {}", comments[0].1);
    drop(comments);

    let github = TestGitHubForLib::new_empty()
        .with_search_results(vec![make_open_pr_with_author(1, "feat/x", "s", "bob")]);
    let processor = processor_with_calc(&github, "1.3.0");
    let event = opened_pr_event(
        "a223-none",
        make_pr_activity_payload(42, "abc1234", "feat/my-feature", "dev"),
    );
    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("handle_pull_request_activity should succeed");
    assert_eq!(github.bot_login_calls().await, 0);
}

fn merged_release_branch_event(author: &str) -> ProcessingEvent {
    ProcessingEvent {
        event_id: "a223-merged".into(),
        correlation_id: "corr-a223-merged".into(),
        event_type: EventType::PullRequestMerged,
        repository: RepositoryInfo {
            owner: "acme".into(),
            name: "app".into(),
            default_branch: "main".into(),
        },
        payload: serde_json::json!({
            "pull_request": {
                "head": { "ref": "release/v1.0.0", "sha": "c".repeat(40), "repo": { "full_name": "acme/app" } },
                "user": { "login": author },
                "base": { "ref": "main", "repo": { "full_name": "acme/app" } },
                "number": 101,
                "merge_commit_sha": "d".repeat(40)
            }
        }),
        received_at: Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id: 0,
    }
}

/// A merged human PR from `release/v1.0.0` in the same repository must not be
/// routed to the release (tagging) path; it is handled as a regular merged PR.
#[tokio::test]
async fn test_merged_human_authored_release_branch_pr_does_not_take_release_path() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_with_calc(&github, "1.1.0");

    let result = processor
        .handle_merged_pull_request(&merged_release_branch_event("mallory"))
        .await;

    assert!(
        !matches!(
            result,
            Ok(release_orchestrator::OrchestratorResult::TaggedRelease)
        ),
        "human PR must not take the release-tagging path, got: {result:?}"
    );
    let log = github.call_log().await;
    assert!(!log.contains(&"create_tag"), "{log:?}");
    assert!(!log.contains(&"create_release"), "{log:?}");
    assert!(github.delete_branch_calls().await.is_empty());
}

/// The merged-PR route fails closed when the bot login cannot be resolved.
#[tokio::test]
async fn test_merged_release_branch_pr_fails_closed_when_bot_login_lookup_fails() {
    let github = TestGitHubForLib::new_empty().with_bot_login_error();
    let processor = processor_with_calc(&github, "1.1.0");

    let result = processor
        .handle_merged_pull_request(&merged_release_branch_event("release-regent[bot]"))
        .await;

    assert!(result.is_err(), "lookup failure must propagate: {result:?}");
    let log = github.call_log().await;
    assert!(!log.contains(&"create_tag"), "{log:?}");
}

/// A bot-authored merged release PR is still routed to the release path.
#[tokio::test]
async fn test_merged_bot_authored_release_branch_pr_takes_release_path() {
    let github = TestGitHubForLib::new_empty();
    let processor = processor_with_calc(&github, "1.1.0");

    let result = processor
        .handle_merged_pull_request(&merged_release_branch_event("release-regent[bot]"))
        .await;

    assert!(
        matches!(
            result,
            Ok(release_orchestrator::OrchestratorResult::TaggedRelease)
        ),
        "bot PR must take the release path, got: {result:?}"
    );
}

/// Batch refresh: a human-authored `release/v9.0.0` PR is not the queued
/// release and is refreshed like a regular feature PR.
#[tokio::test]
async fn test_batch_refresh_treats_human_authored_release_pattern_pr_as_regular_pr() {
    use crate::traits::github_operations::IssueComment;

    let human_pr = make_open_pr_with_author(95, "release/v9.0.0", "sha-h", "mallory");
    let normal_pr = make_open_pr_with_author(31, "feat/real-feature", "sha-real", "alice");
    let marker = |id| IssueComment {
        id,
        body: format!("{}\nOld version", pr_status_commenter::PR_STATUS_MARKER),
        user_login: None,
    };
    let github = TestGitHubForLib::new_empty()
        .with_search_results(vec![human_pr, normal_pr])
        .with_stored_issue_comments(95, vec![marker(70)])
        .with_stored_issue_comments(31, vec![marker(71)]);
    let processor = processor_with_calc(&github, "0.2.0");

    MergedPullRequestHandler::handle_merged_pull_request(
        &processor,
        &merged_feature_pr_event("a223-batch-human"),
    )
    .await
    .expect("handle_merged_pull_request should succeed");

    let updates = github.update_comment_calls.lock().await;
    assert!(
        updates.iter().any(|(id, _)| *id == 70),
        "human PR must be refreshed as a regular PR: {updates:?}"
    );
    let normal = updates.iter().find(|(id, _)| *id == 71).expect("refreshed");
    assert!(
        !normal.1.contains("9.0.0"),
        "human PR must not be queued release; got: {}",
        normal.1
    );
}

/// Batch refresh: a bot-authored release PR is excluded from candidates and
/// annotates the others; a lookup failure skips the refresh (fail closed, no
/// comment updated).
#[tokio::test]
async fn test_batch_refresh_bot_release_pr_is_queued_and_lookup_failure_skips_refresh() {
    use crate::traits::github_operations::IssueComment;

    let marker = |id| IssueComment {
        id,
        body: format!("{}\nOld version", pr_status_commenter::PR_STATUS_MARKER),
        user_login: None,
    };
    let prs = || {
        vec![
            make_open_pr_with_author(95, "release/v9.0.0", "sha-b", "release-regent[bot]"),
            make_open_pr_with_author(31, "feat/real-feature", "sha-real", "alice"),
        ]
    };

    let github = TestGitHubForLib::new_empty()
        .with_search_results(prs())
        .with_stored_issue_comments(95, vec![marker(70)])
        .with_stored_issue_comments(31, vec![marker(71)]);
    let processor = processor_with_calc(&github, "0.2.0");
    MergedPullRequestHandler::handle_merged_pull_request(
        &processor,
        &merged_feature_pr_event("a223-batch-bot"),
    )
    .await
    .expect("handle_merged_pull_request should succeed");
    {
        let updates = github.update_comment_calls.lock().await;
        assert!(!updates.iter().any(|(id, _)| *id == 70));
        let normal = updates.iter().find(|(id, _)| *id == 71).expect("refreshed");
        assert!(normal.1.contains("9.0.0"), "got: {}", normal.1);
    }

    let github = TestGitHubForLib::new_empty()
        .with_bot_login_error()
        .with_search_results(prs())
        .with_stored_issue_comments(31, vec![marker(71)]);
    let processor = processor_with_calc(&github, "0.2.0");
    processor
        .refresh_open_feature_pr_comments("acme", "app", 0, &config::ReleaseRegentConfig::default())
        .await;
    assert!(github.update_comment_calls.lock().await.is_empty());
}

/// If the bot login cannot be resolved while looking for a queued release, the
/// feature PR status comment degrades to "no queued release" (as it already
/// does when the search itself fails) instead of failing the whole event.
#[tokio::test]
async fn test_feature_pr_status_comment_degrades_to_no_queued_release_when_bot_login_lookup_fails()
{
    let bot_pr = make_open_pr_with_author(91, "release/v9.0.0", "s2", "release-regent[bot]");
    let github = TestGitHubForLib::new_empty()
        .with_bot_login_error()
        .with_search_results(vec![bot_pr]);
    let processor = processor_with_calc(&github, "1.3.0");
    let event = opened_pr_event(
        "a223-degrade",
        make_pr_activity_payload(42, "abc1234", "feat/my-feature", "dev"),
    );

    processor
        .handle_pull_request_activity(&event)
        .await
        .expect("annotation lookup failure must not fail the event");

    let comments = github.issue_comments.lock().await;
    assert_eq!(
        comments.len(),
        1,
        "the feature comment must still be posted"
    );
    assert!(comments[0].1.contains("1.3.0"), "got: {}", comments[0].1);
    assert!(
        !comments[0].1.contains("9.0.0"),
        "no queued release may be claimed; got: {}",
        comments[0].1
    );
}
