//! Release automation for Release Regent
//!
//! This module implements the [`ReleaseAutomator`], which is responsible for
//! creating GitHub releases when release pull requests are merged.
//!
//! ## Responsibilities
//!
//! When [`EventType::ReleasePrMerged`] arrives in the event loop, the automator:
//!
//! 1. **Extracts** the version from the merged PR using a three-level fallback chain:
//!    - Branch name: `{branch_prefix}/{version_prefix}{version}` (e.g. `release/v1.2.3`
//!      with the default `version_prefix = "v"`, or `release/1.2.3` with an empty prefix).
//!    - PR title: first `v`-prefixed semver token (e.g. `chore(release): v1.2.3`).
//!      **Note:** the title scan always looks for a `v`-prefixed token regardless of
//!      `version_prefix`; users with a custom or empty prefix should ensure the branch
//!      name source (step 1) is correct.
//!    - PR body: first semver token with an optional `v` prefix.
//!      Fails with [`CoreError::InvalidInput`] only if no valid semver is found in any
//!      of the three sources.
//! 2. **Extracts** the merge commit SHA from the webhook payload.
//! 3. **Creates an annotated Git tag** pointing to the merge commit.
//! 4. **Extracts** the changelog from the PR body.
//! 5. **Creates a GitHub release** using the tag, with the changelog as release
//!    notes and the pre-release flag set when the version contains a pre-release
//!    identifier.
//! 6. **Deletes the release branch** after a successful release (non-fatal on
//!    failure — the release has already been published).
//!
//! ## Idempotency
//!
//! All operations are safe to retry:
//!
//! - If `create_tag` returns [`CoreError::NotSupported`] (tag already exists),
//!   the automator checks whether a matching release also exists via
//!   `get_release_by_tag`.
//!   - **Release exists**: return `Ok(AutomatorResult::Created { release })` — already done.
//!   - **Release absent**: skip tag creation and proceed from step 4 onward to
//!     create the release using the existing tag.
//! - Other GitHub API failures are propagated so the event loop can retry.
//!
//! ## Usage
//!
//! ```rust,ignore
//! use release_regent_core::release_automator::{ReleaseAutomator, AutomatorConfig};
//!
//! let config = AutomatorConfig::default();
//! let automator = ReleaseAutomator::new(config, &github);
//! let result = automator
//!     .automate("myorg", "myrepo", &event, "corr-id-001")
//!     .await?;
//! ```

use crate::{
    config::ErrorHandlingConfig,
    release_orchestrator::extract_changelog_from_pr_body,
    retry::retry_with_backoff,
    traits::{
        event_source::ProcessingEvent,
        github_operations::{CreateReleaseParams, GitHubOperations, Release},
    },
    versioning::{SemanticVersion, VersionCalculator},
    CoreError, CoreResult,
};
use tracing::{info, warn};

// ─────────────────────────────────────────────────────────────────────────────
// Public types
// ─────────────────────────────────────────────────────────────────────────────

/// Configuration for the [`ReleaseAutomator`].
#[derive(Debug, Clone)]
pub struct AutomatorConfig {
    /// Branch name prefix; combined with the version to form `release/v1.2.3`.
    ///
    /// Defaults to `"release"`.
    pub branch_prefix: String,

    /// Sentinel that marks the start of the changelog section in the PR body.
    ///
    /// Defaults to `"## Changelog"`.
    pub changelog_header: String,

    /// Version prefix prepended to the semver when forming tag names and branch names.
    ///
    /// For example, `"v"` (the default) produces tag `v1.2.3`; an empty string
    /// produces `1.2.3`.
    ///
    /// Defaults to `"v"`.
    pub version_prefix: String,

    /// Whether to ask GitHub to auto-generate release notes from commits and
    /// pull requests when creating the GitHub release.
    ///
    /// When `true` the `generate_release_notes` flag in the GitHub API
    /// request is set, causing GitHub to append its own notes to the body.
    /// When `false` (the default) only the changelog extracted from the PR
    /// body is used.
    ///
    /// Defaults to `false`.
    pub generate_release_notes: bool,

    /// Whether the GitHub release should be created as a draft.
    ///
    /// When `true` the `draft` flag in the GitHub API request is set,
    /// causing GitHub to create the release as a draft instead of
    /// publishing it immediately. When `false` (the default) the release
    /// is published right away.
    ///
    /// Defaults to `false`.
    pub draft: bool,

    /// Retry policy applied to transient GitHub API failures encountered
    /// while automating a GitHub release.
    ///
    /// Defaults to [`ErrorHandlingConfig::default`].
    pub error_handling: ErrorHandlingConfig,
}

impl Default for AutomatorConfig {
    fn default() -> Self {
        Self {
            branch_prefix: "release".to_string(),
            changelog_header: "## Changelog".to_string(),
            version_prefix: "v".to_string(),
            generate_release_notes: false,
            draft: false,
            error_handling: ErrorHandlingConfig::default(),
        }
    }
}

/// The outcome of a single [`ReleaseAutomator::automate`] call.
#[derive(Debug, Clone)]
pub enum AutomatorResult {
    /// The GitHub release is ready — either freshly created or already present.
    ///
    /// When the matching Git tag **and** GitHub release both existed before this
    /// call, no new resources are created and this variant is returned
    /// unchanged, making the operation safe to retry.
    Created {
        /// The created (or previously existing) GitHub release.
        release: Release,
    },
}

// ─────────────────────────────────────────────────────────────────────────────
// ReleaseAutomator
// ─────────────────────────────────────────────────────────────────────────────

/// Automates GitHub release creation from merged release pull requests.
///
/// Generic over `G` so that tests can inject an inline test double while
/// production code uses the real `GitHubClient`.
pub struct ReleaseAutomator<'a, G: GitHubOperations> {
    config: AutomatorConfig,
    github: &'a G,
}

impl<'a, G: GitHubOperations + Send + Sync> ReleaseAutomator<'a, G> {
    /// Create a new automator.
    ///
    /// # Parameters
    /// - `config`: Automator configuration (branch prefix, changelog header).
    /// - `github`: Reference to the `GitHubOperations` implementation to use.
    pub fn new(config: AutomatorConfig, github: &'a G) -> Self {
        Self { config, github }
    }

    /// Retry a GitHub operation using this automator's configured
    /// [`ErrorHandlingConfig`] retry policy.
    ///
    /// Thin wrapper around [`retry_with_backoff`] that captures
    /// `self.config.error_handling` so call sites only need to supply the
    /// operation name, correlation ID, and the operation itself.
    async fn retry<T, F, Fut>(
        &self,
        operation_name: &str,
        correlation_id: Option<&str>,
        f: F,
    ) -> CoreResult<T>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = CoreResult<T>>,
    {
        retry_with_backoff(
            &self.config.error_handling,
            operation_name,
            correlation_id,
            f,
        )
        .await
    }

    /// Run the release automation workflow for a merged release PR.
    ///
    /// Reads required data from `event.payload` using standard GitHub webhook
    /// field paths.  Missing fields cause [`CoreError::InvalidInput`] so the
    /// event loop can distinguish a malformed payload (permanent) from a
    /// transient API error.
    ///
    /// # Parameters
    /// - `owner`: Repository owner / organisation.
    /// - `repo`: Repository name.
    /// - `event`: The [`ProcessingEvent`] of type [`EventType::ReleasePrMerged`].
    /// - `correlation_id`: Tracing correlation ID propagated from the event.
    ///
    /// # Errors
    ///
    /// - [`CoreError::InvalidInput`] — the PR head repository is not the base
    ///   repository (fork PR) or repository information is missing, the branch
    ///   name cannot be parsed as a semantic version, or the payload is missing
    ///   required fields.
    /// - [`CoreError::GitHub`] — a GitHub API call failed for a non-idempotent
    ///   reason.
    #[tracing::instrument(skip(self, event), fields(owner, repo, correlation_id))]
    pub async fn automate(
        &self,
        owner: &str,
        repo: &str,
        event: &ProcessingEvent,
        correlation_id: &str,
    ) -> CoreResult<AutomatorResult> {
        // Defence in depth (#222): the event classifier and the event loop
        // already refuse fork PRs, but `automate` creates a tag and a release
        // and deletes a branch, so it re-verifies that the PR head lives in the
        // base repository before doing anything else. Fails closed on missing
        // repository information.
        //
        // Deliberately NOT requiring `is_release_pr_branch` here: a merged
        // release PR may legitimately be recognised through the title/body
        // fallback in `extract_version_from_pr` (e.g. a renamed branch), and
        // the repository-identity check is what guards against forged inputs.
        if let Err(rejection) = payload_release_pr_head_repo_rejection(&event.payload) {
            warn!(
                owner,
                repo,
                reason = ?rejection,
                correlation_id,
                "Refusing to automate release: PR head is not in the base repository"
            );
            return Err(CoreError::invalid_input(
                "payload",
                crate::FORK_PAYLOAD_REJECTED,
            ));
        }

        // Defence in depth (#223): only a PR authored by the App's own bot
        // identity is a release PR. A failed lookup fails closed and the error
        // propagates unchanged so the caller can retry.
        let bot_login = self.github.get_app_bot_login().await?;
        if let Err(rejection) = payload_release_pr_author_rejection(&event.payload, &bot_login) {
            warn!(
                owner,
                repo,
                reason = ?rejection,
                correlation_id,
                "Refusing to automate release: PR was not authored by this GitHub App"
            );
            return Err(CoreError::invalid_input(
                "payload",
                crate::AUTHOR_PAYLOAD_REJECTED,
            ));
        }

        let (branch, merge_sha, pr_body, pr_title) = extract_payload_fields(event)?;
        let version = extract_version_from_pr(
            &branch,
            &pr_title,
            &pr_body,
            &self.config.branch_prefix,
            &self.config.version_prefix,
        )?;
        let tag_name = format!("{}{version}", self.config.version_prefix);

        info!(
            owner, repo, branch = %branch, tag = %tag_name, sha = %merge_sha,
            correlation_id, "Automating GitHub release for merged release PR"
        );

        // Create the annotated Git tag, handling the idempotent case where the
        // tag already exists.
        if let Some(existing) = self
            .ensure_tag_and_get_existing_release(owner, repo, &tag_name, &merge_sha, correlation_id)
            .await?
        {
            // Tag and release both exist — this is a full idempotent retry.
            // Still attempt branch cleanup: a previous run may have succeeded at
            // tag+release creation but failed before (or during) deletion.
            if let Err(e) = self
                .retry("delete_branch", Some(correlation_id), || {
                    self.github.delete_branch(owner, repo, &branch)
                })
                .await
            {
                warn!(
                    error = %e, branch = %branch,
                    "Failed to delete release branch in idempotent path; continuing"
                );
            } else {
                tracing::debug!(branch = %branch, "Deleted release branch (idempotent path)");
            }
            return Ok(AutomatorResult::Created { release: existing });
        }

        // Extract changelog and create the GitHub release.
        let changelog = extract_changelog_from_pr_body(&pr_body, &self.config.changelog_header);
        let is_prerelease = version.is_prerelease();

        let release = self
            .retry("create_release", Some(correlation_id), || {
                self.github.create_release(
                    owner,
                    repo,
                    CreateReleaseParams {
                        tag_name: tag_name.clone(),
                        name: Some(tag_name.clone()),
                        body: Some(changelog.clone()),
                        draft: self.config.draft,
                        prerelease: is_prerelease,
                        generate_release_notes: self.config.generate_release_notes,
                        target_commitish: Some(merge_sha.clone()),
                    },
                )
            })
            .await?;

        info!(
            release_id = release.id, tag = %tag_name, prerelease = is_prerelease,
            "Created GitHub release"
        );

        // Delete the release branch (non-fatal on failure).
        if let Err(e) = self
            .retry("delete_branch", Some(correlation_id), || {
                self.github.delete_branch(owner, repo, &branch)
            })
            .await
        {
            warn!(
                error = %e, branch = %branch,
                "Failed to delete release branch after release creation; continuing"
            );
        } else {
            tracing::debug!(branch = %branch, "Deleted release branch");
        }

        Ok(AutomatorResult::Created { release })
    }

    // ── Private helpers ────────────────────────────────────────────────────

    /// Create the annotated Git tag for `tag_name` at `merge_sha`.
    ///
    /// Returns `Ok(Some(release))` when the tag **and** release already exist
    /// (idempotent resumption).  Returns `Ok(None)` when the caller should
    /// continue and create the release.
    ///
    /// # Errors
    ///
    /// Returns the underlying `CoreError` on any non-idempotent GitHub API
    /// failure.
    async fn ensure_tag_and_get_existing_release(
        &self,
        owner: &str,
        repo: &str,
        tag_name: &str,
        merge_sha: &str,
        correlation_id: &str,
    ) -> CoreResult<Option<Release>> {
        let tag_message = format!("Release {tag_name}");
        match self
            .retry("create_tag", Some(correlation_id), || {
                self.github.create_tag(
                    owner,
                    repo,
                    tag_name,
                    merge_sha,
                    Some(tag_message.clone()),
                    None,
                )
            })
            .await
        {
            Ok(_) => Ok(None),
            Err(CoreError::NotSupported { .. }) => {
                // Tag already exists; check whether a release also exists.
                tracing::debug!(tag = %tag_name, "Tag already exists; checking for existing release");
                match self
                    .retry("get_release_by_tag", Some(correlation_id), || {
                        self.github.get_release_by_tag(owner, repo, tag_name)
                    })
                    .await
                {
                    Ok(existing_release) => {
                        info!(
                            tag = %tag_name, release_id = existing_release.id,
                            "Release already exists for tag; returning idempotent result"
                        );
                        Ok(Some(existing_release))
                    }
                    Err(CoreError::NotFound { .. } | CoreError::NotSupported { .. }) => {
                        // Tag exists but release does not — fall through to create release.
                        tracing::debug!(
                            tag = %tag_name,
                            "Tag exists but release is absent; creating release from existing tag"
                        );
                        Ok(None)
                    }
                    Err(other) => Err(other),
                }
            }
            Err(other) => Err(other),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Free helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Extract the required fields from a `ReleasePrMerged` webhook payload.
///
/// Returns `(branch, merge_sha, pr_body, pr_title)`.  The `pr_title` defaults
/// to an empty string when `pull_request.title` is absent.
///
/// # Errors
///
/// Returns [`CoreError::InvalidInput`] when `pull_request.head.ref` is absent
/// or when neither `merge_commit_sha` nor `pull_request.head.sha` are present.
// `CoreError` is a large enum used uniformly throughout the codebase.
// The same allow is applied to `extract_version_from_branch` and other free
// functions in this file for the same reason.
#[allow(clippy::result_large_err)]
fn extract_payload_fields(event: &ProcessingEvent) -> CoreResult<(String, String, String, String)> {
    let branch = event
        .payload
        .get("pull_request")
        .and_then(|pr| pr.get("head"))
        .and_then(|h| h.get("ref"))
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            CoreError::invalid_input(
                "payload",
                "ReleasePrMerged payload is missing pull_request.head.ref",
            )
        })?
        .to_string();

    let merge_sha = event
        .payload
        .get("pull_request")
        .and_then(|pr| pr.get("merge_commit_sha"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            event
                .payload
                .get("pull_request")
                .and_then(|pr| pr.get("head"))
                .and_then(|h| h.get("sha"))
                .and_then(serde_json::Value::as_str)
        })
        .ok_or_else(|| {
            CoreError::invalid_input(
                "payload",
                "ReleasePrMerged payload is missing both \
                 merge_commit_sha and pull_request.head.sha",
            )
        })?
        .to_string();

    let pr_body = event
        .payload
        .get("pull_request")
        .and_then(|pr| pr.get("body"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();

    let pr_title = event
        .payload
        .get("pull_request")
        .and_then(|pr| pr.get("title"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();

    Ok((branch, merge_sha, pr_body, pr_title))
}

/// Extract a [`SemanticVersion`] from a release branch name.
///
/// Expects the branch to start with `{branch_prefix}/{version_prefix}` followed by a valid
/// semantic version string, e.g. `"release/v1.2.3"` or `"release/v1.0.0-rc.1"` when
/// `version_prefix` is `"v"`, or `"release/1.2.3"` when `version_prefix` is `""`.
///
/// # Errors
///
/// Returns [`CoreError::InvalidInput`] when:
/// - The branch name does not start with `{branch_prefix}/{version_prefix}`.
/// - The version suffix is not a valid semantic version.
///
/// # Examples
///
/// ```
/// use release_regent_core::release_automator::extract_version_from_branch;
///
/// let v = extract_version_from_branch("release/v1.2.3", "release", "v").unwrap();
/// assert_eq!(v.to_string(), "1.2.3");
///
/// let pre = extract_version_from_branch("release/v1.0.0-rc.1", "release", "v").unwrap();
/// assert!(pre.is_prerelease());
///
/// // Empty version prefix: branch has no version prefix.
/// let v2 = extract_version_from_branch("release/1.2.3", "release", "").unwrap();
/// assert_eq!(v2.to_string(), "1.2.3");
///
/// assert!(extract_version_from_branch("feature/abc", "release", "v").is_err());
/// ```
// `CoreError` is a large enum used uniformly throughout the codebase.
// Boxing it would require changing the entire `CoreResult<T>` type alias — a
// project-wide refactor. Allow the lint here as it is consistent with the
// existing pattern in `release_orchestrator.rs` and other modules.
#[allow(clippy::result_large_err)]
pub fn extract_version_from_branch(
    branch: &str,
    branch_prefix: &str,
    version_prefix: &str,
) -> CoreResult<SemanticVersion> {
    let prefix = format!("{branch_prefix}/{version_prefix}");
    let version_str = branch.strip_prefix(&prefix).ok_or_else(|| {
        CoreError::invalid_input(
            "branch",
            format!(
                "Branch '{branch}' does not match the expected release branch \
                 pattern '{branch_prefix}/{version_prefix}<version>'"
            ),
        )
    })?;
    VersionCalculator::parse_version(version_str)
}

/// Extract a [`SemanticVersion`] from a release PR using a three-level fallback chain.
///
/// The chain is evaluated in priority order:
///
/// 1. **Branch name** — delegates to [`extract_version_from_branch`]; succeeds
///    for branches matching `{branch_prefix}/{version_prefix}{semver}`.
/// 2. **PR title** — scans whitespace-separated tokens for the first one that
///    starts with `v` *and* is a valid semantic version
///    (e.g. `chore(release): v1.2.3` → `1.2.3`).  **Note:** this step always
///    looks for a `v`-prefixed token, regardless of the configured
///    `version_prefix`.  Users with a custom or empty `version_prefix` should
///    ensure that step 1 (branch name) succeeds; if the branch name is
///    unavailable or unparseable the title fallback may not match their format.
/// 3. **PR body** — scans whitespace-separated tokens for the first valid
///    semantic version with an optional `v` prefix
///    (e.g. `v1.2.3` or `1.2.3`).
///
/// Returns [`CoreError::InvalidInput`] when no valid semver can be extracted
/// from any of the three sources.
///
/// [`extract_version_from_branch`] is **unchanged** by this addition; all
/// existing call sites that use it directly are unaffected.
///
/// # Parameters
///
/// - `branch`: PR head branch name (e.g. `release/v1.2.3`).
/// - `title`: PR title string (e.g. `chore(release): v1.2.3`).
/// - `body`: PR body text.
/// - `branch_prefix`: Release branch prefix (e.g. `release`).
/// - `version_prefix`: Version prefix used in branch names (e.g. `"v"` or `""`).
///
/// # Errors
///
/// Returns [`CoreError::InvalidInput`] when all three sources fail to yield a
/// valid semantic version.
///
/// # Examples
///
/// ```
/// use release_regent_core::release_automator::extract_version_from_pr;
///
/// // Branch name wins when valid.
/// let v = extract_version_from_pr("release/v1.2.3", "no version", "no version", "release", "v")
///     .unwrap();
/// assert_eq!(v.to_string(), "1.2.3");
///
/// // Falls back to title when branch is not a release branch.
/// let v = extract_version_from_pr("feature/x", "chore(release): v2.0.0", "", "release", "v")
///     .unwrap();
/// assert_eq!(v.to_string(), "2.0.0");
/// ```
// `CoreError` is a large enum used uniformly throughout the codebase.
// Boxing it would require changing the entire `CoreResult<T>` type alias — a
// project-wide refactor. Allow the lint here as it is consistent with the
// existing pattern.
#[allow(clippy::result_large_err)]
pub fn extract_version_from_pr(
    branch: &str,
    title: &str,
    body: &str,
    branch_prefix: &str,
    version_prefix: &str,
) -> CoreResult<SemanticVersion> {
    // Step 1: branch name.
    match extract_version_from_branch(branch, branch_prefix, version_prefix) {
        Ok(version) => return Ok(version),
        Err(ref e) => {
            tracing::debug!(
                branch,
                error = %e,
                "Branch version extraction failed; trying PR title"
            );
        }
    }

    // Step 2: PR title — require a `v`-prefixed token.
    if let Some(version) = find_version_token(title, true) {
        tracing::debug!(
            ?title,
            "Extracted version from PR title after branch name failed"
        );
        return Ok(version);
    }
    tracing::debug!(
        ?title,
        "PR title contained no v-prefixed semver token; trying PR body"
    );

    // Step 3: PR body — `v` prefix is optional.
    // Note: tokens starting with a digit (e.g. `3.14.1`, `2026.4.7`) are also
    // scanned here which could produce false positives in prose-heavy bodies.
    // This is an accepted trade-off: body scanning is only reached after both
    // branch name and PR title have failed.
    if let Some(version) = find_version_token(body, false) {
        tracing::debug!("Extracted version from PR body after branch name and title failed");
        return Ok(version);
    }

    Err(CoreError::invalid_input(
        "version",
        format!(
            "Could not extract a valid semantic version from branch '{branch}', \
             PR title, or PR body"
        ),
    ))
}

/// Scan `text` for the first whitespace-separated token that is a valid semver.
///
/// Surrounding punctuation (`:`, `,`, `(`, `)`, `[`, `]`, etc.) is stripped
/// from each token before parsing so that tokens like `v1.2.3,` or `(v1.2.3)`
/// are recognised correctly.
///
/// When `require_v_prefix` is `true`, only tokens that begin with `v` (followed
/// by a digit) are considered.  When `false`, a `v` prefix is stripped when
/// present but is not required.
fn find_version_token(text: &str, require_v_prefix: bool) -> Option<SemanticVersion> {
    for token in text.split_whitespace() {
        // Strip common surrounding punctuation that cannot appear in semver.
        // The trailing `.` in prose like "version v3.1.4." is intentionally
        // included; `trim_matches` only strips from the absolute edges so it
        // will not discard the dots within `1.2.3`.)
        let token = token.trim_matches(|c: char| {
            matches!(
                c,
                ':' | ';' | ',' | '.' | '(' | ')' | '[' | ']' | '{' | '}' | '!' | '?' | '\'' | '"'
            )
        });

        let starts_with_v = token.starts_with('v');

        if require_v_prefix {
            if !starts_with_v {
                continue;
            }
            // Reject tokens like "version" where 'v' is followed by a non-digit.
            if !token
                .get(1..)
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            {
                continue;
            }
        } else if !starts_with_v && !token.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }

        if let Ok(version) = VersionCalculator::parse_version(token) {
            return Some(version);
        }
    }
    None
}

/// Returns `true` when the branch name starts with the release branch prefix
/// Check whether `branch` looks like a release PR branch
/// (`{branch_prefix}/{version_prefix}`).
///
/// **This is a prefix-only check.** It does not validate that the version
/// suffix is a valid semantic version. For example, `"release/vnot-valid"`
/// returns `true` even though [`extract_version_from_branch`] would return an
/// error for that branch. Use this function as a lightweight pre-filter and
/// call [`extract_version_from_branch`] whenever you need to parse or validate
/// the version.
///
/// # Examples
///
/// ```
/// use release_regent_core::release_automator::is_release_pr_branch;
///
/// assert!(is_release_pr_branch("release/v1.2.3", "release", "v"));
/// assert!(is_release_pr_branch("release/v1.0.0-rc.1", "release", "v"));
/// // Prefix-only: "release/vnot-valid" passes the prefix check even though
/// // extract_version_from_branch would reject the version suffix.
/// assert!(is_release_pr_branch("release/vnot-valid", "release", "v"));
/// assert!(!is_release_pr_branch("feature/my-feature", "release", "v"));
/// assert!(!is_release_pr_branch("release/not-a-version", "release", "v"));
/// // Empty version prefix: branch has the form "release/<version>".
/// // Both "release/1.2.3" and "release/v1.2.3" match the "release/" prefix.
/// assert!(is_release_pr_branch("release/1.2.3", "release", ""));
/// assert!(is_release_pr_branch("release/v1.2.3", "release", ""));
/// ```
#[must_use]
pub fn is_release_pr_branch(branch: &str, branch_prefix: &str, version_prefix: &str) -> bool {
    let prefix = format!("{branch_prefix}/{version_prefix}");
    branch.starts_with(&prefix)
}

/// Why a pull request was rejected as a release-PR candidate by the
/// head-repository check.
///
/// Returned by [`release_pr_head_repo_rejection`] and
/// [`payload_release_pr_head_repo_rejection`]. The `Display` form is a short,
/// stable, log-friendly reason string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadRepoRejection {
    /// The head repository's `full_name` differs from the base repository's
    /// `full_name`: the PR comes from a fork (or any other foreign repository).
    ForeignHeadRepository {
        /// Full name of the head repository.
        head: String,
        /// Full name of the base repository.
        base: String,
    },
    /// The head or base repository information is absent or empty (for
    /// example the fork was deleted, or the payload is malformed). The check
    /// fails closed.
    MissingRepositoryInfo,
}

impl std::fmt::Display for HeadRepoRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignHeadRepository { head, base } => write!(
                f,
                "head repository `{head}` differs from base repository `{base}` (fork pull request)"
            ),
            Self::MissingRepositoryInfo => {
                write!(f, "head or base repository information is missing")
            }
        }
    }
}

/// Compare head and base repository identity.
///
/// Full names are always required and compared case-insensitively. Numeric
/// repository ids (stable across renames and not reusable by another
/// repository) are compared in addition when available:
///
/// - an id that is present but `0` is treated as malformed and rejected with
///   [`HeadRepoRejection::MissingRepositoryInfo`];
/// - when both ids are present and differ the PR is rejected with
///   [`HeadRepoRejection::ForeignHeadRepository`], even if the names match
///   (for example a recreated or renamed-over repository);
/// - when either id is absent the comparison falls back to the full names only.
fn compare_head_and_base_repo(
    head_full_name: Option<&str>,
    base_full_name: Option<&str>,
    head_id: Option<u64>,
    base_id: Option<u64>,
) -> Result<(), HeadRepoRejection> {
    match (head_full_name, base_full_name) {
        (Some(head), Some(base)) if !head.is_empty() && !base.is_empty() => {
            if head_id == Some(0) || base_id == Some(0) {
                return Err(HeadRepoRejection::MissingRepositoryInfo);
            }
            if let (Some(h), Some(b)) = (head_id, base_id) {
                if h != b {
                    return Err(HeadRepoRejection::ForeignHeadRepository {
                        head: head.to_string(),
                        base: base.to_string(),
                    });
                }
            }
            // GitHub repository names are case-insensitive.
            if head.eq_ignore_ascii_case(base) {
                Ok(())
            } else {
                Err(HeadRepoRejection::ForeignHeadRepository {
                    head: head.to_string(),
                    base: base.to_string(),
                })
            }
        }
        _ => Err(HeadRepoRejection::MissingRepositoryInfo),
    }
}

/// Check that a pull request's head branch lives in the **base repository**.
///
/// A release PR is only ever created by Release Regent itself, on a branch in
/// the base repository. A pull request from a fork can carry any head ref name
/// (including `release/v9.0.0`) while bypassing every branch ruleset of the
/// base repository, so a head ref matching the release pattern is only
/// meaningful when the head repository is the base repository.
///
/// Returns `Ok(())` when `head.repo.full_name == base.repo.full_name`
/// (case-insensitive). Fails closed: empty/missing repository information is
/// rejected.
///
/// When both repositories carry a non-zero numeric `id` the ids are compared as
/// well and must be equal (the full names must match in every case). An id of
/// `0` is treated as "unknown" on this path (test doubles and some providers do
/// not populate it) and falls back to the full-name comparison. The payload
/// path ([`payload_release_pr_head_repo_rejection`]) instead rejects `0`.
///
/// The `fork` flag of the head repository is deliberately **not** used on its
/// own: a base repository that is itself a fork would then reject all of its
/// own release PRs. The full-name comparison already rejects every
/// cross-repository (fork) pull request.
///
/// # Errors
///
/// Returns a [`HeadRepoRejection`] describing why the PR is not eligible.
pub fn release_pr_head_repo_rejection(
    pr: &crate::traits::github_operations::PullRequest,
) -> Result<(), HeadRepoRejection> {
    let known_id = |id: u64| (id != 0).then_some(id);
    compare_head_and_base_repo(
        Some(pr.head.repo.full_name.as_str()),
        Some(pr.base.repo.full_name.as_str()),
        known_id(pr.head.repo.id),
        known_id(pr.base.repo.id),
    )
}

/// Same check as [`release_pr_head_repo_rejection`] but for a raw webhook
/// payload, using `pull_request.head.repo.full_name` and
/// `pull_request.base.repo.full_name`.
///
/// A `null` `head.repo` (deleted fork) is rejected (fails closed). When both
/// `head.repo.id` and `base.repo.id` are present they must be equal. An `id`
/// key that is present but is not a positive `u64` (a string, float, negative
/// number, `null`, bool, array, object, or `0`) is rejected as
/// [`HeadRepoRejection::MissingRepositoryInfo`] (malformed). Only a truly
/// absent `id` key falls back to the full names alone.
///
/// Unlike the struct path ([`release_pr_head_repo_rejection`]), where an id of
/// `0` means "unknown" because test doubles do not populate it, this payload
/// path rejects `0` as malformed: real webhook payloads never carry it.
///
/// # Errors
///
/// Returns a [`HeadRepoRejection`] describing why the PR is not eligible.
pub fn payload_release_pr_head_repo_rejection(
    payload: &serde_json::Value,
) -> Result<(), HeadRepoRejection> {
    // `None` = key absent (fall back to names); `Some(Err)` = present but not a u64.
    let repo_id = |pointer: &str| -> Result<Option<u64>, HeadRepoRejection> {
        payload.pointer(pointer).map_or(Ok(None), |v| {
            v.as_u64()
                .map(Some)
                .ok_or(HeadRepoRejection::MissingRepositoryInfo)
        })
    };
    let head_id = repo_id("/pull_request/head/repo/id")?;
    let base_id = repo_id("/pull_request/base/repo/id")?;
    compare_head_and_base_repo(
        payload
            .pointer("/pull_request/head/repo/full_name")
            .and_then(serde_json::Value::as_str),
        payload
            .pointer("/pull_request/base/repo/full_name")
            .and_then(serde_json::Value::as_str),
        head_id,
        base_id,
    )
}

/// Why a pull request was rejected by the author check (#223).
///
/// Returned by [`release_pr_author_rejection`] and
/// [`payload_release_pr_author_rejection`]. The `Display` form is a short,
/// single-line message. Logins are attacker-influenced input, so callers should
/// keep them out of error text returned to event sources and log the rejection
/// with `Debug` formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorRejection {
    /// Authored by someone other than the App's bot identity.
    ForeignAuthor {
        /// Login of the actual author.
        actual: String,
        /// Expected bot login.
        expected: String,
    },
    /// Author login missing, empty or malformed; fails closed.
    MissingAuthorInfo,
}

impl std::fmt::Display for AuthorRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignAuthor { actual, expected } => write!(
                f,
                "pull request author '{actual}' is not the App bot '{expected}'"
            ),
            Self::MissingAuthorInfo => write!(f, "pull request author is unknown"),
        }
    }
}

/// Compare an optional author login with the expected bot login.
///
/// ASCII case-insensitive exact match (GitHub logins are case-insensitive;
/// Unicode folding is deliberately not applied). Fails closed when the actual
/// login or the expected login is missing or empty.
fn compare_author(actual: Option<&str>, expected_login: &str) -> Result<(), AuthorRejection> {
    match actual {
        Some(actual) if !actual.is_empty() && !expected_login.is_empty() => {
            if actual.eq_ignore_ascii_case(expected_login) {
                Ok(())
            } else {
                Err(AuthorRejection::ForeignAuthor {
                    actual: actual.to_string(),
                    expected: expected_login.to_string(),
                })
            }
        }
        _ => Err(AuthorRejection::MissingAuthorInfo),
    }
}

/// Check that a pull request was authored by `expected_login`.
///
/// A release PR is only ever opened by the App's own bot identity
/// (`{app-slug}[bot]`). The comparison is an ASCII case-insensitive exact match
/// on `pr.user.login`. Fails closed: a missing or empty author login, or an
/// empty `expected_login`, is rejected as [`AuthorRejection::MissingAuthorInfo`].
///
/// # Errors
///
/// Returns an [`AuthorRejection`] when the author differs or is unknown.
pub fn release_pr_author_rejection(
    pr: &crate::traits::github_operations::PullRequest,
    expected_login: &str,
) -> Result<(), AuthorRejection> {
    compare_author(pr.user.login.as_deref(), expected_login)
}

/// Payload variant of [`release_pr_author_rejection`] using `/pull_request/user/login`.
///
/// A missing, `null`, non-string or empty login (or an empty `expected_login`)
/// is rejected as [`AuthorRejection::MissingAuthorInfo`]. No other payload field
/// (`sender`, `merged_by`, ...) is consulted.
///
/// # Errors
///
/// Returns an [`AuthorRejection`] when the author differs or is unknown.
pub fn payload_release_pr_author_rejection(
    payload: &serde_json::Value,
    expected_login: &str,
) -> Result<(), AuthorRejection> {
    compare_author(
        payload
            .pointer("/pull_request/user/login")
            .and_then(serde_json::Value::as_str),
        expected_login,
    )
}

#[cfg(test)]
#[path = "release_automator_tests.rs"]
mod tests;
