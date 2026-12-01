# Behavioral Assertions

**Last Updated**: 2026-05-09
**Status**: Updated — enterprise config hierarchy assertions added (ADR-007)

## Overview

This document defines testable behavioral assertions for Release Regent that serve as the foundation for black-box testing, implementation validation, and system verification. Each assertion is implementation-agnostic and defines expected system behavior.

## Release PR Management Assertions

### Timing and Performance

**BA-1**: Release PR creation must complete within 30 seconds of receiving a merged PR webhook event.

*Operational Definition*: "Complete" means the entire workflow from webhook receipt to GitHub API completion, including validation, configuration loading, version calculation, and PR creation/update operations.

*Measurement*: 95th percentile response time under normal load conditions.

*Implementation Note*: Includes error handling and logging time but excludes GitHub API propagation delays.

### Version Management

**BA-2**: Version calculations must never downgrade an existing release PR's version.

*Behavior*: If calculated version is lower than existing PR version, preserve existing version and update changelog only. Log warning about version downgrade attempt.

*Edge Case*: Manual version overrides that specify lower versions should be rejected with clear error message.

**BA-3**: PR updates must preserve existing version if calculated version is lower or equal.

*Lower Version*: Preserve existing version, update changelog, log warning.
*Equal Version*: Preserve version, merge changelog content, no warning.
*Higher Version*: Update to new version, replace changelog, update branch if needed.

### Branch and Naming

**BA-4**: Branch naming must be consistent across all operations using pattern `release/v{major}.{minor}.{patch}`.

*Standard Format*: `release/v1.2.3` for regular versions.
*Pre-release Format*: `release/v1.2.3-alpha.1` for pre-release versions.
*Conflict Resolution*: Append timestamp if branch already exists: `release/v1.2.3-1642674000`.

**BA-5**: Branch conflicts must be resolved with timestamped fallback naming.

*Primary Attempt*: Use standard branch name format.
*Conflict Resolution*: Append Unix timestamp: `release/v{version}-{timestamp}`.
*Maximum Attempts*: Try up to 5 different names before failing.

### Changelog Management

**BA-6**: Changelog updates must merge new content with existing content for same versions.

*Merging Strategy*:

- Parse existing changelog by sections (Features, Bug Fixes, Breaking Changes, Other)
- Append new content to appropriate sections
- Deduplicate identical entries by commit SHA
- Preserve chronological order within sections

*Deduplication Logic*:

```markdown
# Existing changelog has:
### Features
- feat(auth): add OAuth support (abc123)

# New changelog has:
### Features
- feat(auth): add OAuth support (abc123)  # Duplicate - skip
- feat(api): add rate limiting (def456)   # New - include

# Result:
### Features
- feat(auth): add OAuth support (abc123)
- feat(api): add rate limiting (def456)
```

### Configuration and Templates

**BA-7**: Configuration templates must support all documented template variables.

*Required Variables*:

- `{version}`: Semantic version (e.g., "1.2.3")
- `{version_tag}`: Version with prefix (e.g., "v1.2.3")
- `{changelog}`: Generated changelog content
- `{commit_count}`: Number of commits since last release
- `{date}`: Current date in ISO 8601 format

*Error Handling*: Missing or invalid variables should use fallback template or fail fast with clear error message.

**BA-8**: Release branches must be created from the correct base branch specified in configuration.

*Default Base*: "main" branch unless overridden in configuration.
*Validation*: Verify base branch exists before creating release branch.
*Error Handling*: Fail with clear error if base branch doesn't exist.

### Search and Matching

**BA-9**: PR searches must only match release branches owned by the application.

*Search Pattern*: Use head branch filter `release/*` to find release PRs.
*Ownership Verification*: Verify branch was created by Release Regent (not manual branches).
*Conflict Avoidance*: Skip PRs created manually with similar naming patterns.

## Release Automation Assertions

### Timing and Performance

**BA-10**: GitHub releases must be created within 30 seconds of merging a release PR.

*Operational Definition*: From release PR merge webhook receipt to GitHub release creation completion.

*Includes*: Version extraction, release notes generation, tag creation, and release publication.

*Excludes*: GitHub notification propagation and branch cleanup (which can happen asynchronously).

### Version and Metadata

**BA-11**: Git tags must point to the exact merge commit SHA from the release PR.

*Tag Target*: Use `merge_commit_sha` from pull request webhook payload.
*Validation*: Verify merge commit SHA is present before creating tag.
*Error Handling*: Fail release creation if merge commit SHA is missing.

**BA-12**: Release notes must be extracted from the release PR body content.

*Extraction Strategy*:

1. Search for changelog section markers: `### Changes`, `## Changes`, `# Changes`, `## Changelog`, `### Changelog`
2. Extract content from marker to end of section (before `### Metadata` or `---`)
3. Use extracted content as GitHub release notes
4. Fallback to full PR body if no changelog section found

*PR Body Format*:

```markdown
## Release v1.2.3

### Changes
#### Features
- feat(auth): add OAuth support
#### Bug Fixes
- fix(parser): handle malformed commits

### Metadata
- Commits: 15 changes since v1.2.0
- Generated: 2025-07-19T10:30:00Z
```

**BA-13**: Version extraction from release PR must handle both branch names and PR titles.

*Priority Order*:

1. Extract from branch name: `release/v1.2.3` → `1.2.3`
2. Fallback to PR title parsing: `chore(release): v1.2.3` → `1.2.3`
3. Fallback to PR body parsing for version information
4. Fail if no valid version found in any location

*Validation*: All extracted versions must pass semantic versioning validation.

### Release Management

**BA-14**: Release branch cleanup must occur after successful release creation.

*Cleanup Order*:

1. Create GitHub release and tag successfully
2. Attempt to delete release branch
3. If cleanup fails, log error but don't fail the release process
4. Continue with success response since release was created

*Error Handling*: Branch cleanup failures should be logged but not block release creation.

**BA-15**: Pre-release versions must be marked appropriately in GitHub releases.

*Detection Logic*: Version contains pre-release identifiers (e.g., "1.2.3-alpha.1", "1.2.3-beta.2")
*GitHub Release Flag*: Set `prerelease: true` for versions with pre-release identifiers
*Draft Flag*: Respect configuration setting for draft releases

**BA-16**: Release creation must not proceed if version extraction fails.

*Validation*: Version extraction must succeed before any GitHub operations
*Error Response*: Provide clear error message indicating why version extraction failed
*No Partial State*: Don't create tags or releases if version is invalid

**BA-17**: Tag creation conflicts must be handled gracefully with clear error messages.

*Conflict Detection*: GitHub API returns 422 if tag already exists
*Error Message*: "Tag v1.2.3 already exists in repository owner/repo"
*Recovery*: Don't attempt to overwrite existing tags
*Logging*: Log detailed context for troubleshooting duplicate tag scenarios

## System-Wide Assertions

### Error Handling and Reliability

**BA-18**: Failed GitHub API calls must retry with exponential backoff up to 5 times.

## PR Comment Command Assertions

### Bump-Floor Override (`!release major|minor|patch`)

**BA-19**: A `!release major` command on an open PR must apply label `rr:override-major` to the
**PR the comment was posted on** (the feature PR), not to the release PR.

*Preconditions*: `allow_override = true`; commented-upon PR is open; commenter has Write access.

*Expected*:

- Label `rr:override-major` is present on the feature PR after the event is processed.
- Any previously applied `rr:override-minor` or `rr:override-patch` label on that same
  feature PR is absent.
- A confirmation comment is posted on the feature PR stating the override intent and
  explaining it will apply when the PR is merged.
- No labels are applied to the release PR at this point.

*Logging*: An `info!` event is recorded with `feature_pr_number`, `commenter_login`, and
`correlation_id`.

**BA-20**: An `rr:override-*` label on a PR that is closed without merging must have no
effect on any future orchestration run.

*Sequence*:

1. Feature PR #55 receives `!release major` → `rr:override-major` applied to PR #55.
2. PR #55 is closed without merging.
3. An unrelated PR #56 merges.

*Expected*:

- `handle_merged_pull_request` reads labels from the **merged PR #56** (not PR #55).
- No `rr:override-*` label is found on PR #56.
- Orchestration proceeds with the normally-calculated version; no floor is applied.

**BA-21**: When a PR carrying an `rr:override-*` label is merged, the floor must be applied
during that merge's orchestration run.

*Preconditions*: Feature PR #55 has label `rr:override-major`; current released version
is `1.2.3`; PR #55 contains only a `fix:` commit (calculated next version = `1.2.4`).

*Expected after PR #55 merges*:

- `handle_merged_pull_request` reads `rr:override-major` from merged PR #55.
- Floor = `next_major(1.2.3)` = `2.0.0`.
- Effective version = `max(1.2.4, 2.0.0)` = `2.0.0`.
- Orchestrator is called with `2.0.0` (not `1.2.4`).
- The resulting release PR reflects version `2.0.0`.

**BA-22**: The bump-floor must be a minimum constraint; it must never lower a version that
conventional commits determine should be higher.

*Scenario*: Merged PR contains `BREAKING CHANGE:` commits (major bump required, calculated
version = `2.0.0`); PR carries label `rr:override-minor`.

*Expected*: Effective version is `2.0.0` (calculated), not a minor-bumped version. The
`BREAKING CHANGE:` commits win regardless of the `rr:override-minor` floor.

**BA-23**: An audit comment must be posted on the release PR when a version floor is applied
during orchestration.

*Preconditions*: Merged PR carries `rr:override-major`; floor raises effective version from
`1.2.4` to `2.0.0`.

*Expected*: After orchestration, a comment is posted on the resulting release PR starting
with `🔼 **Release Regent**:` and identifying the source PR number and the version that
was raised.

*Not expected*: No audit comment is posted when the floor does not change the effective
version (i.e. `effective_version == calculated_version`).

**BA-24**: A confirmation comment must be posted on the feature PR when an override label is
recorded.

*Preconditions*: `!release patch` is posted on open feature PR #77.

*Expected*:

- Label `rr:override-patch` is applied to PR #77.
- A comment is posted on PR #77 starting with `✅ **Release Regent**:` confirming the
  override and explaining it will be applied when PR #77 is merged.

**BA-25**: Posting a new `!release` command on the same PR replaces any existing override
label on that PR.

*Preconditions*: Feature PR #55 already has `rr:override-major`.

*Sequence*: Contributor posts `!release minor` on PR #55.

*Expected*:

- `rr:override-minor` is present on PR #55.
- `rr:override-major` is absent from PR #55.
- A new confirmation comment is posted on PR #55 noting the replacement.

**BA-26**: A `!set-version` command posted on a non-release PR must be
rejected with a scope rejection comment; no PR must be modified and the orchestrator must
not be called.

*Preconditions*:

- `allow_override = true`.
- Open feature PR #90, head branch `feat/my-feature` (does not start with `release/v`).
- Commenter has Write access.

*Sequence*: Contributor posts `!set-version 2.0.0` on PR #90.

*Expected*:

- `get_pull_request` is called to retrieve PR #90.
- A comment is posted on PR #90 containing `⚠️` and instructing the commenter to re-post
  on the release PR.
- The `ReleaseOrchestrator` is **not** called.
- No label is added to or removed from any PR.
- The event is acknowledged without error.

**BA-27**: A `!release` or `!set-version` command from a user without sufficient repository
permissions must be rejected silently: no comment is posted on the PR, and no PR is modified
and the orchestrator is not invoked. (Amended for #224: previously a `❌` rejection comment
was posted. The rejection is still logged and counted, see BA-76.)

*Preconditions*:

- `allow_override = true`.
- Open feature PR #88; commenter `@someone` has `Read` access (not Write/Maintain/Admin).

*Sequence*: `@someone` posts `!release major` on PR #88.

*Expected*:

- `get_collaborator_permission` is called and returns `Read`.
- **No** comment is posted on PR #88 (the user is not told anything, so unauthorized users
  cannot make the App post noise or probe its behavior).
- `get_pull_request` is not called.
- No label is added to or removed from any PR.
- The `ReleaseOrchestrator` is **not** called.
- One `command rejected` WARN event with `reason = "insufficient_permission"` is logged and
  the rejected-command counter is incremented once (BA-76).
- The event is acknowledged without error.

**BA-27a**: A `!release` command posted on the release PR must be rejected with a reply
pointing the commenter to the feature PR; no label may change.

*Preconditions*:

- `allow_override = true`.
- Open PR #91 with head branch `release/v1.3.0`, same-repository head, authored by the
  Release Regent GitHub App bot (the same release-PR definition as the `!set-version` guard,
  see BA-26).
- Commenter has Write access.

*Sequence*: Contributor posts `!release major` on PR #91.

*Expected*:

- A comment is posted on PR #91 containing `⚠️` and instructing the commenter to post
  `!release` on the feature PR instead.
- No label is added to or removed from any PR.
- One `command rejected` WARN event with `reason = "wrong_pr_type"` is logged and the counter
  is incremented once (BA-76).
- The event is acknowledged without error.

*Lookalike branches*: A PR whose head branch starts with `release/v` but whose head
repository is a fork, or which is not authored by the App bot, is a feature PR; `!release`
on it is accepted as in BA-19.

**BA-28**: When a release PR is merged, all open PRs bearing `rr:override-*` labels must
have those labels removed and receive an informational cleanup comment.

*Preconditions*:

- Feature PR #55 has `rr:override-major`.
- Feature PR #60 has `rr:override-minor`.
- Release PR (head: `release/v1.3.0`) is open.

*Sequence*: Release PR merges.

*Expected*:

- `handle_merged_pull_request` detects head branch starts with `release/v`.
- Normal orchestration runs.
- `search_pull_requests` (or equivalent) is called for open PRs with `rr:override-major`,
  `rr:override-minor`, and `rr:override-patch` labels.
- `rr:override-major` is removed from PR #55; a cleanup comment is posted on PR #55.
- `rr:override-minor` is removed from PR #60; a cleanup comment is posted on PR #60.
- Cleanup comments contain `ℹ️` and instruct the contributor to re-post `!release` if the
  intent still applies.
- Cleanup errors are logged as `warn!` and do **not** fail the event processing.

**BA-29**: Malformed commit messages must not block release PR creation for valid commits.

*Processing Strategy*:

1. Parse all commits using conventional commit parser
2. Successfully parsed commits go into appropriate changelog sections
3. Malformed commits go into "Other Changes" section with basic formatting
4. Continue processing with warning log about malformed commits

*Other Changes Format*:

```markdown
### Other Changes
- [abc1234] Fix the thing (by @username)
- [def5678] Update docs (by @maintainer)
```

**BA-30**: Concurrent webhook processing must not create duplicate release PRs for the same version.

*Concurrency Control*:

- Process webhooks sequentially per repository
- Use optimistic locking for PR updates with ETags
- Check for existing PRs before creating new ones
- Handle race conditions with conflict detection and retry

### Data Integrity

**BA-31**: All operations must be idempotent and safe to retry on failure.

*PR Creation*: Check for existing PR before creating new one
*PR Updates*: Use conditional updates with ETags when possible
*Tag Creation*: Verify tag doesn't exist before creation
*Release Creation*: Check for existing release before creation

**BA-32**: Error messages must include correlation IDs for troubleshooting.

*Correlation ID Format*: `req_{uuid}` (e.g., "req_abc123def456")
*Propagation*: Pass correlation ID through all operations and log entries
*Error Context*: Include correlation ID in all error responses and notifications

### Validation and Security

**BA-33**: Version parsing must strictly follow semantic versioning specification.

*Valid Formats*:

- `1.2.3` (release)
- `1.2.3-alpha.1` (pre-release)
- `1.2.3+build.1` (build metadata)

*Invalid Formats*:

- `v1.2.3` (prefix not allowed in parsing)
- `1.2` (missing patch version)
- `1.2.3.4` (too many components)

**BA-34**: Webhook signature validation must be enforced for all incoming requests.

*Validation Method*: HMAC-SHA256 using configured webhook secret
*Header*: Verify `X-Hub-Signature-256` header matches computed signature
*Timing Attack Prevention*: Use constant-time comparison for signature verification
*Rejection*: Return HTTP 401 for invalid signatures

**BA-35**: Repository configuration must be validated before processing begins.

*Validation Scope*:

- Required fields present (branches.main, version_prefix)
- Template syntax valid (no undefined variables)
- External commands exist and are executable
- URLs and paths properly formatted

*Error Handling*:

- Fail fast with detailed validation errors
- Provide field-specific guidance for fixes
- Include examples of correct configuration

## Testing Implementation

### Verification Methods

Each behavioral assertion can be verified through:

**Black-box Testing**: External observation of system behavior without implementation knowledge

**Integration Testing**: Testing against real GitHub API with test repositories

**Property-based Testing**: Generate random valid inputs and verify behavior properties hold

**Performance Testing**: Measure timing assertions under various load conditions

### Test Scenarios

**Happy Path Tests**: Verify normal operation under expected conditions

**Edge Case Tests**: Test boundary conditions and unusual but valid inputs

**Error Condition Tests**: Verify proper error handling and recovery

**Concurrency Tests**: Test behavior under concurrent access patterns

**Security Tests**: Verify security assertions and attack resistance

### Measurement Infrastructure

**Timing Measurement**:

- Start timer at webhook receipt
- End timer at final GitHub API completion
- Measure 95th percentile across multiple test runs

**Correlation Tracking**:

- Generate correlation IDs for all test operations
- Verify correlation ID appears in all related log entries
- Trace operations across system boundaries

**State Verification**:

- Verify GitHub state matches expected outcomes
- Check PR content, branch names, tag creation
- Validate release metadata and notes

This comprehensive set of behavioral assertions provides clear, testable specifications for Release Regent that address all the gaps identified in the spec feedback while maintaining implementation independence.

## Repository Configuration Source Assertions

These assertions define behaviour for `GitHubConfigurationProvider` — the component that
resolves configuration across five levels. See
[ADR-007](../../adr/ADR-007-enterprise-config-hierarchy.md) and
[FR-6/FR-8](../requirements/functional-requirements.md).

### Config File Resolution

**BA-36**: A repository that contains `.release-regent.toml` in its root on the default
branch must have that file used as its per-repository configuration, overriding global
defaults.

*Preconditions*: `.release-regent.toml` exists at the root of the default branch of
`myorg/my-repo`; its content specifies `versioning.strategy = "external"`.

*Sequence*: A merge event arrives for `myorg/my-repo`.

*Expected*:

- `get_file_content("myorg", "my-repo", ".release-regent.toml", default_branch)` is called.
- The returned content is parsed as TOML.
- `get_merged_config` returns a config with `versioning.strategy = External`.
- The global default strategy is **not** used.

**BA-37**: When `.release-regent.toml` does not exist in the repository root, the global
defaults must be used without raising an error.

*Preconditions*: `.release-regent.toml` does not exist for `myorg/vanilla-repo`.

*Expected*:

- `get_file_content` is called for `.release-regent.toml` and returns `Ok(None)`.
- `load_repository_config` returns `Ok(None)`.
- `get_merged_config` returns the global config unchanged.
- No error is propagated; the event is processed normally.

**BA-39**: A repository dotfile with a parse error (invalid TOML) must fail the event
with `CoreError::Config`; it must **not** silently fall back to global defaults.

*Preconditions*: `.release-regent.toml` in `myorg/broken-repo` contains invalid TOML
(e.g., `versioning = : bad`).

*Expected*:

- File content is fetched successfully.
- Parsing fails.
- `load_repository_config` returns `Err(CoreError::Config(…))`.
- The event processing fails; the error includes the repository name and parse details.
- No version calculation or PR operation is attempted.

**BA-40**: A repository dotfile that fails schema validation (required field missing,
value out of range) must fail the event with `CoreError::Config`, not fall back to
global defaults.

*Preconditions*: `.release-regent.toml` in `myorg/invalid-config-repo` is valid TOML but
specifies an unknown versioning strategy (`versioning.strategy = "magic"`).

*Expected*:

- File is fetched and parsed successfully.
- Validation fails.
- `load_repository_config` returns `Err(CoreError::Config(…))`.
- The event processing fails with a description of the validation error.

### Error Handling

**BA-41**: A non-404 GitHub API error during config file fetch (e.g., HTTP 503, network
timeout) must propagate as `CoreError::GitHub` and fail the event. The standard retry
policy applies.

*Preconditions*: GitHub API returns HTTP 503 when fetching `.release-regent.toml`.

*Expected*:

- `get_file_content` returns `Err(CoreError::GitHub(…))`.
- `load_repository_config` propagates the error.
- The event fails and is eligible for retry (transient error category per error-handling spec).
- The cache entry for `myorg/repo` is **not** updated.

**BA-42**: A parse or validation error must invalidate any existing cache entry for the
repository so that a corrected dotfile is picked up on the very next event.

*Preconditions*: A valid cache entry exists for `myorg/my-repo` (from a previous event).
Then the dotfile is changed to contain invalid TOML.

*Sequence*: A new event arrives after the TTL has expired and the invalidated file is
fetched.

*Expected*:

- The stale cache entry is not used after TTL expiry.
- The new fetch sees the invalid TOML.
- The event fails with `CoreError::Config`.
- The cache entry for `myorg/my-repo` is cleared (not updated with the invalid result).
- A subsequent event, once the TOML is fixed, fetches and caches the corrected config.

### Caching

**BA-43**: Within the 300-second TTL window, a second event for the same repository must
use the cached config and must not issue a second `get_file_content` call.

*Preconditions*: First event for `myorg/cached-repo` fetches and caches the config.
Second event arrives 30 seconds later (within TTL).

*Expected*:

- `get_file_content` is called exactly once across both events.
- Both events use identical configuration values.

**BA-44**: After the 300-second TTL expires, the next event for that repository must
re-fetch the dotfile via the GitHub API.

*Preconditions*: Config was cached at T=0. Next event arrives at T=301.

*Expected*:

- `get_file_content` is called again at T=301.
- If the file has changed since T=0, the new content is used.

### `LoadOptions` Contract

**BA-45**: When `LoadOptions.installation_id` is `None` (CLI mode), `load_repository_config`
must not make any GitHub API call. It must fall back to searching `CONFIG_DIR` for a
local file named `{owner}-{repo}.toml`.

*Preconditions*: CLI invokes `get_merged_config("myorg", "my-repo", LoadOptions::default())`;
no local file exists in `CONFIG_DIR`.

*Expected*:

- No `get_file_content` call is made.
- `load_repository_config` returns `Ok(None)`.
- Global defaults are used.

**BA-46**: When `LoadOptions.installation_id` is `Some(id)`, the provider must scope the
GitHub client to that installation before fetching the config file.

*Preconditions*: Event for installation `42345` of `myorg/my-repo` triggers config load.

*Expected*:

- `github_client.scoped_to(42345)` is called before `get_file_content`.
- `get_file_content` is called on the scoped client, not the root client.

**BA-47**: When `LoadOptions.default_branch` is `None`, the provider must fall back to
`"main"` as the ref for `get_file_content`.

*Preconditions*: `LoadOptions { installation_id: Some(42345), default_branch: None, … }`.

*Expected*:

- `get_file_content(…, "main")` is called.

*Note*: Callers should always populate `default_branch` from the webhook payload when
available; this fallback exists only as a safety net.

### App-Level Fallback

**BA-48**: When no metadata repository is accessible for an org (App not installed,
network error, or repository absent), the provider must use only the app-level config
(local `CONFIG_DIR/release-regent.toml`) as the effective top of the hierarchy, emit a
`warn!`, and continue processing the event.

*Preconditions*: `myorg/.release-regent` does not exist or the App is not installed on it.

*Expected*:

- `get_installation_id_for_repo("myorg", ".release-regent")` returns an error or `None`.
- A `warn!` is emitted identifying the org and reason.
- The merge proceeds using only app-level + repo dotfile (if present).
- The event is **not** failed.

**BA-49**: The app-level config (local `CONFIG_DIR/release-regent.toml`) must always be
loaded as the second level in the merge, regardless of metadata repo availability.

*Preconditions*: Both `CONFIG_DIR/release-regent.toml` and `myorg/.release-regent/global.toml`
exist and are valid.

*Expected*:

- App-level is loaded first.
- Global policy is merged on top, overriding unlocked app-level fields.
- The resulting config reflects global policy values for fields present in `global.toml`.

## Global Policy Assertions

**BA-50**: An org with a valid `global.toml` in its metadata repository must have those
settings applied to all repositories in the org that do not have conflicting locked fields.

*Preconditions*: `myorg/.release-regent/global.toml` sets `versioning.strategy = "external"`;
`myorg/repo-a` has no dotfile; `myorg/repo-b` has a dotfile that sets `versioning.strategy = "conventional"`.

*Expected for `myorg/repo-a`*: effective strategy is `external` (global policy applied).
*Expected for `myorg/repo-b`*: effective strategy is `conventional` (repo overrides unlocked field).

**BA-51**: A valid `global.toml` that cannot be parsed (invalid TOML) must hard-fail
all events for repositories in that org.

*Preconditions*: `myorg/.release-regent/global.toml` contains a syntax error.

*Expected*:

- `load_global_policy("myorg")` returns `Err(CoreError::Config)`.
- The event processing fails with a message identifying the offending file.
- No version calculation or PR operation is attempted.
- The global policy cache entry for `myorg` is **not** updated.

**BA-51a**: A previously valid `global.toml` that becomes invalid after TTL expiry must
evict the stale cache entry; the stale (valid) config must not continue to be served.

*Preconditions*:

- First event for `myorg` fetches and caches a valid `global.toml` with
  `versioning.strategy = "conventional"`.
- 601 seconds later (TTL expired), `global.toml` is replaced with an invalid file
  (TOML syntax error).
- A second event for any repo in `myorg` arrives after the TTL has expired.

*Expected*:

- `load_global_policy` re-fetches (cache expired); `parse_and_validate` fails.
- The stale cache entry is evicted — not retained.
- The second event fails with `Err(CoreError::Config)` identifying the offending file.
- A subsequent event after the file is corrected re-fetches and caches the corrected config.

**BA-52**: An absent `global.toml` (file not found) must skip the global level silently
without error.

*Preconditions*: `myorg/.release-regent` exists and the App is installed, but `global.toml`
is absent.

*Expected*:

- `get_file_content(…, "global.toml", …)` returns `Ok(None)`.
- No error is propagated.
- Merge continues with app-level → group (if applicable) → repo.

**BA-53**: The global policy cache must expire after 600 seconds. Within the TTL, a
second event for any repo in the same org must not re-fetch `global.toml`.

*Preconditions*: First event for any repo in `myorg` fetches and caches `global.toml`.
Second event for a different repo in `myorg` arrives 60 seconds later.

*Expected*:

- `get_file_content` for `global.toml` is called exactly once across both events.
- Both events use the same global policy values.

## Group Policy Assertions

**BA-54**: A repository dotfile declaring `group = "platform"` must cause the provider to
fetch `{org}/.release-regent/groups/platform.toml` and apply it between global policy
and the repo dotfile.

*Preconditions*: `myorg/.release-regent/groups/platform.toml` exists and sets
`releases.draft = true`. `myorg/platform-api/.release-regent.toml` declares
`group = "platform"` and does not set `releases.draft`.

*Expected*:

- `get_file_content(…, "groups/platform.toml", …)` is called.
- Effective config has `releases.draft = true` (from group policy).

**BA-55**: A repository dotfile declaring `group = "engineering"` when
`groups/engineering.toml` does not exist must emit a `warn!`, skip the group level, and
continue processing normally.

*Preconditions*: `myorg/.release-regent/groups/engineering.toml` is absent.

*Expected*:

- `get_file_content` for the group file returns `Ok(None)`.
- A `warn!` is emitted: `"Group 'engineering' declared in myorg/some-repo but no group config found"`.
- The merge continues with global policy → repo dotfile.
- The event is **not** failed.

**BA-56**: A repository dotfile that does not declare `group` must not trigger any group
policy fetch.

*Preconditions*: `myorg/ungrouped-repo/.release-regent.toml` has no `group` field.

*Expected*:

- `get_file_content` is **not** called for any path under `groups/`.

**BA-57**: An invalid group policy file (present but unparseable) must hard-fail events
for repositories in that group.

*Preconditions*: `myorg/.release-regent/groups/broken.toml` contains invalid TOML.
`myorg/repo-x/.release-regent.toml` declares `group = "broken"`.

*Expected*:

- `load_group_config("myorg", "broken")` returns `Err(CoreError::Config)`.
- The event for `myorg/repo-x` fails with a clear error.
- The group policy cache entry for `myorg/broken` is **not** populated.

**BA-58**: The group policy cache must expire after 300 seconds per group name within an org.

*Preconditions*: Two repos both in group `"platform"` generate events 30 seconds apart.

*Expected*:

- `get_file_content` for `groups/platform.toml` is called exactly once.
- Both events use the same group policy values.

## Lock Assertions

**BA-59**: A field listed in `global.toml`'s `locked_fields` must not be overridable by
group policy.

*Preconditions*:

- `global.toml` sets `versioning.strategy = "conventional"` with
  `locked_fields = ["versioning.strategy"]`.
- `groups/mobile.toml` sets `versioning.strategy = "external"`.
- `myorg/mobile-app/.release-regent.toml` declares `group = "mobile"`.

*Expected*:

- Effective `versioning.strategy` is `"conventional"` (global lock wins).
- A `warn!` is emitted identifying the field, the locked value, and the level that
  attempted the override.
- The event is **not** failed.

**BA-60**: A field listed in `global.toml`'s `locked_fields` must not be overridable by
a repository dotfile.

*Preconditions*:

- `global.toml` has `locked_fields = ["versioning.allow_override"]` and
  `versioning.allow_override = false`.
- `myorg/some-repo/.release-regent.toml` sets `versioning.allow_override = true`.

*Expected*:

- Effective `versioning.allow_override` is `false` (global lock wins).
- A `warn!` is emitted.
- The event is **not** failed.

**BA-61**: A field listed in a group policy's `locked_fields` must not be overridable by
a repository dotfile, provided global did not already lock a different value.

*Preconditions*:

- `global.toml` does **not** lock `releases.draft`.
- `groups/platform.toml` sets `releases.draft = true` with
  `locked_fields = ["releases.draft"]`.
- `myorg/platform-api/.release-regent.toml` declares `group = "platform"` and sets
  `releases.draft = false`.

*Expected*:

- Effective `releases.draft` is `true` (group lock wins).
- A `warn!` is emitted.

**BA-62**: A group policy must not be able to remove a lock set by global policy.

*Preconditions*:

- `global.toml` has `locked_fields = ["versioning.strategy"]`.
- `groups/frontend.toml` does **not** list `versioning.strategy` in its own
  `locked_fields`, and sets `versioning.strategy = "external"`.

*Expected*:

- `versioning.strategy` remains locked (global lock cannot be removed).
- `groups/frontend.toml`'s value for `versioning.strategy` is silently discarded.
- A `warn!` is emitted.

**BA-63**: A non-lockable field (e.g. `release_pr.title_template`) listed in a
`locked_fields` array must be silently ignored with a `warn!`; it must not be treated
as a real lock.

*Preconditions*:

- `global.toml` sets `locked_fields = ["release_pr.title_template"]`.
- `myorg/some-repo/.release-regent.toml` sets
  `release_pr.title_template = "custom: ${version}"`.

*Expected*:

- `release_pr.title_template` is **not** locked.
- The repo's `title_template` value is used.
- A `warn!` is emitted for the invalid lock path.

**BA-64**: A `locked_fields` array present in a repository dotfile must be silently
ignored with a `warn!`; it must not affect the active lock set.

*Preconditions*:

- `myorg/some-repo/.release-regent.toml` contains
  `locked_fields = ["versioning.strategy"]`.

*Expected*:

- `versioning.strategy` is **not** locked (repo dotfiles cannot add locks).
- A `warn!` is emitted.
- All other fields in the repo dotfile are applied normally.

**BA-65**: Lock accumulation is additive: group policy may add new locks to fields that
global did not lock; the combined lock set applies for the repo dotfile step.

*Preconditions*:

- `global.toml` has `locked_fields = ["versioning.strategy"]`.
- `groups/backend.toml` has `locked_fields = ["releases.draft"]` (a different field).
- `myorg/backend-api/.release-regent.toml` declares `group = "backend"` and sets
  both `versioning.strategy = "external"` and `releases.draft = false`.

*Expected*:

- Active locks after group merge: `{"versioning.strategy", "releases.draft"}`.
- `versioning.strategy` is locked to global's value.
- `releases.draft` is locked to group's value (`true`).
- Both override attempts in the repo dotfile are silently discarded with `warn!`.

## Repository Allow-List Assertions

These assertions define behavior for the repository allow-list and exclude-list
filters applied in `ReleaseRegentWebhookHandler` (server crate). See
[FR-9](../requirements/functional-requirements.md#fr-9-repository-scoping-for-large-organizations)
and
[operations/configuration.md](../operations/configuration.md#repository-allow-list-and-exclude-list-bootstrap-level-outside-the-merge-hierarchy).

### Allow-List Assertions

**BA-66**: An event for a repository whose `owner/repo` matches a configured
allow-list glob pattern must be forwarded for processing.

*Preconditions*: `allowed_repos = ["myorg/service-*"]`. Webhook arrives for
`myorg/service-api`.

*Expected*: The event is converted and sent to the processing channel; no `warn!`
about the allow-list is logged.

**BA-67**: An event for a repository whose `owner/repo` does not match any
configured pattern must be dropped before configuration loading or any GitHub API
call, without changing the HTTP response returned to GitHub.

*Preconditions*: `allowed_repos = ["myorg/service-*"]`. Webhook arrives for
`myorg/unrelated-repo`.

*Expected*:

- A `warn!` is logged identifying the repository and event ID.
- The event is never sent to the processing channel.
- `handle_event` returns `Ok(())`.
- The HTTP status returned to GitHub is unaffected by the allow-list outcome — it
  reflects only the result of signature validation (fire-and-forget: the response is
  already sent before the allow-list check runs).

**BA-68**: An unset/omitted allow-list configuration must act on every repository
(backward-compatible default).

*Preconditions*: Neither `ALLOWED_REPOS` nor `allowed_repositories` is configured.

*Expected*: Every repository for which the App delivers an event is processed as if
`allowed_repos = ["*"]` were configured.

**BA-69**: An explicitly empty allow-list (`[]`) must deny every repository.

*Preconditions*: `allowed_repos = []` (explicitly configured, not merely omitted).

*Expected*: Every incoming event is dropped; no repository is processed.

**BA-70**: Allow-list matching must be case-insensitive: both the configured pattern
and the incoming `owner/repo` are lowercased before matching.

*Preconditions*: `allowed_repos = ["MyOrg/*"]`. Webhook arrives for `myorg/repo-a`.

*Expected*: The event is forwarded — the casing difference between the configured
pattern and the incoming repository name does not prevent the match.

**BA-71**: A malformed glob pattern in the allow-list must fail server startup with
an error identifying the offending pattern.

*Preconditions*: `allowed_repos` (or `allowed_repositories`) contains a pattern that
fails to compile as a glob.

*Expected*: The server does not start. The startup error names the specific pattern
that failed to compile. The pattern is not silently treated as a non-matching literal
string.

### Exclude-List Assertions

**BA-72**: A repository matching a configured exclude-list pattern must be dropped
even though it also matches an allow-list pattern. The exclude-list unconditionally
overrides the allow-list, with no "most specific pattern wins" logic.

*Preconditions*: `allowed_repos = ["myorg/*"]`, `excluded_repos =
["myorg/legacy-secrets"]`. Webhook arrives for `myorg/legacy-secrets`.

*Expected*:

- The event matches the allow-list pattern `myorg/*`.
- The event also matches the exclude-list pattern `myorg/legacy-secrets`.
- The exclude-list match wins: the event is dropped before configuration loading or
  any GitHub API call, with the same `warn!` logging and fire-and-forget HTTP
  behavior as a non-matching allow-list repository (see BA-67).
- This holds regardless of pattern specificity — an exact-name entry in the
  exclude-list overrides a broad allow-list glob, and a broad exclude-list glob would
  equally override an exact-name allow-list entry.

**BA-73**: Exclude-list matching must be case-insensitive: both the configured
pattern and the incoming `owner/repo` are lowercased before matching.

*Preconditions*: `allowed_repos = ["myorg/*"]`, `excluded_repos =
["MyOrg/Legacy-Secrets"]`. Webhook arrives for `myorg/legacy-secrets`.

*Expected*: The event is dropped — the casing difference between the configured
exclude pattern and the incoming repository name does not prevent the exclude match.

**BA-74**: An unset or explicitly empty exclude-list must exclude nothing. Unlike the
allow-list (where an explicit empty list is a deny-all kill switch, see BA-69), an
empty or omitted exclude-list is simply the "no exclusions" default — this is not a
special case and must not be confused with BA-69's allow-list semantics.

*Preconditions*: `allowed_repos = ["myorg/*"]`. Neither `EXCLUDED_REPOS` nor
`excluded_repositories` is configured (or `excluded_repos = []` is set explicitly —
both cases behave identically).

*Expected*: Every repository matching the allow-list is processed; no repository is
excluded solely because the exclude-list is unset or empty.

**BA-75**: A malformed glob pattern in the exclude-list must fail server startup with
an error identifying the offending pattern, in the same way as a malformed
allow-list pattern (see BA-71).

*Preconditions*: `excluded_repos` (or `excluded_repositories`) contains a pattern
that fails to compile as a glob.

*Expected*: The server does not start. The startup error names the specific pattern
that failed to compile and identifies which list (exclude vs. allow) it came from.
The pattern is not silently treated as a non-matching literal string.

### Rejected-Command Logging and Metrics

**BA-76**: Every rejected PR comment command must be logged and counted exactly once, with a
bounded reason; commands that were not attempted, or that were not evaluated, must not be
recorded. (#224)

*Recorded*: for each rejection the processor emits one `WARN` event with message
`command rejected` and the fields `repository` (`owner/name`), `pr_number`, `actor` (the
commenter login) and `reason`, and increments the OpenTelemetry counter
`release_regent.command.rejected` by one with a single attribute `reason`. `reason` is one of:

| `reason` | Case |
| --- | --- |
| `insufficient_permission` | Commenter lacks Write/Maintain/Admin access (silent, BA-27) |
| `invalid_syntax` | A line starts with `!set-version` or `!release` but is not a valid command |
| `wrong_pr_type` | `!set-version` on a non-release PR (BA-26) or `!release` on the release PR (BA-27a) |
| `commands_disabled` | A command attempt while `allow_override = false` |
| `invalid_version` | `!set-version` version not greater than current, below `0.0.1`, or below an outstanding override floor |

*Not recorded* (no log event, no counter increment):

- Ordinary comments with no line starting `!set-version` or `!release`.
- Comments from bot accounts (login ending `[bot]`).
- Comments on PRs that are not open (closed or merged), regardless of `allow_override`.
- Accepted commands.
- Attempts where the bot-login, PR or collaborator-permission lookup fails: the error is
  propagated (the event is retried) and nothing is recorded for that attempt.

*Metric availability*: the counter uses the global OpenTelemetry meter and is a no-op until a
`MeterProvider` is installed by the host. The server does not install one yet; OpenTelemetry
export wiring is tracked in #210.
