# Functional Requirements

**Last Updated**: 2026-05-09
**Status**: Updated — FR-6 revised and FR-8 added for enterprise config hierarchy (ADR-007)

## Core Functional Requirements

### FR-1: Webhook Event Processing

**Requirement**: The system must process GitHub webhook events to trigger release workflows.

**Details**:

- Accept and validate `pull_request.closed` webhook events
- Verify webhook signatures for security
- Queue events for sequential processing
- Support correlation ID tracking across the entire workflow
- Handle webhook delivery retries from GitHub
- Restrict processing to an operator-configured repository allow-list; see
  [FR-9](#fr-9-repository-scoping-for-large-organizations) for the full requirement

**Acceptance Criteria**:

- Webhook signature validation using `X-Hub-Signature-256` header
- Events processed within 30 seconds of receipt
- All events logged with unique correlation IDs
- Invalid signatures rejected with appropriate HTTP status codes
- Malformed payloads handled gracefully with error logging

**Priority**: Critical
**Status**: ✅ Complete

### FR-2: Version Calculation

**Requirement**: The system must calculate semantic versions from commit history using conventional commits.

**Details**:

- Parse commit messages using conventional commit format
- Calculate appropriate semantic version bump (major, minor, patch)
- Support external versioning strategies via plugins
- Handle edge cases (no conventional commits, malformed messages)
- Validate calculated versions against semantic versioning rules

**Acceptance Criteria**:

- `feat:` commits trigger minor version bump
- `fix:` commits trigger patch version bump
- `BREAKING CHANGE:` or `!` trigger major version bump
- Invalid semantic versions are rejected with clear error messages
- Malformed commits do not block version calculation for valid commits
- External versioning strategy support via configurable command execution

**Priority**: Critical
**Status**: ✅ Complete

### FR-3: Release Pull Request Management

**Requirement**: The system must create and update release pull requests based on merged changes.

**Details**:

- Create new release PRs when no existing PR for calculated version
- Update existing release PRs with higher versions and new changelog content
- Never downgrade existing PR versions
- Rename branches and PRs when versions change
- Handle branch naming conflicts with fallback strategies

**Acceptance Criteria**:

- Release PR created within 30 seconds of processing merged PR webhook
- PR uses configurable title and body templates
- Branch naming follows consistent pattern: `release/v{major}.{minor}.{patch}`
- Existing PRs updated with higher versions, preserved for lower versions
- Changelog content merged intelligently for same versions
- Branch conflicts resolved with timestamped fallback naming

**Priority**: Critical
**Status**: 🚧 In Progress

### FR-4: Changelog Generation

**Requirement**: The system must generate changelogs from conventional commit messages.

**Details**:

- Group commits by type (Features, Bug Fixes, Breaking Changes)
- Include commit scopes and descriptions
- Support custom changelog templates
- Handle commits without conventional format
- Merge changelog content for PR updates

**Acceptance Criteria**:

- Changelog sections: Features, Bug Fixes, Breaking Changes, Other
- Commit scopes included when available: `feat(auth): add OAuth support`
- Non-conventional commits included in "Other Changes" section
- Custom templates support variable substitution
- Duplicate entries deduplicated when merging changelogs

**Priority**: High
**Status**: ✅ Complete

### FR-5: GitHub Release Creation

**Requirement**: The system must create GitHub releases when release PRs are merged.

**Details**:

- Detect merged release PRs by branch pattern
- Extract version information from PR branch or title
- Create Git tags pointing to merge commit SHA
- Generate release notes from PR body content
- Clean up release branches after successful creation

**Acceptance Criteria**:

- GitHub release created within 30 seconds of release PR merge
- Git tag points to exact merge commit SHA
- Release notes extracted from PR body changelog section
- Pre-release versions marked appropriately in GitHub releases
- Release branch deleted after successful release creation
- Tag creation conflicts handled gracefully

**Priority**: Critical
**Status**: 📋 Planned

### FR-6: Configuration Management

**Requirement**: The system must support flexible, enterprise-grade configuration across
five hierarchical levels with per-field policy locks.

**Details**:

Configuration is resolved in this order (later levels override earlier for unlocked fields):

1. **Built-in defaults** — hard-coded in `ReleaseRegentConfig::default()`.
2. **App-level** — `CONFIG_DIR/release-regent.toml` on local disk. Always present;
   acts as bootstrap and fallback if higher GitHub-sourced levels are unavailable.
3. **Global policy** — `{org}/.release-regent/global.toml` in the metadata repository.
   Org-wide defaults and field locks set by platform teams. Optional.
4. **Group policy** — `{org}/.release-regent/groups/{group}.toml` in the metadata
   repository. Applies to all repositories that declare `group = "{group}"` in their
   dotfile. Optional.
5. **Repository config** — `.release-regent.toml` in the target repository root on its
   default branch. Optional; fetched via GitHub API at event-processing time.

**Per-field locks**:

- Global and group policy files may include `locked_fields = ["versioning.strategy", ...]`.
- A locked field cannot be overridden by any lower level.
- Only designated policy fields are lockable (see [ADR-007](../../adr/ADR-007-enterprise-config-hierarchy.md)).
  Template and notification fields are never lockable.
- Locks accumulate downward; a lower level cannot remove a lock set above it.
- A lower level specifying a value for a locked field is silently ignored with a
  `warn!`; the event is **not** failed.
- `locked_fields` in repository dotfiles is silently ignored with a `warn!`.

**Group membership**:

- A repository declares its group with a top-level `group = "name"` field in its dotfile.
- The provider fetches the corresponding group policy file from the metadata repository.
- A declared group with no corresponding group policy file causes a `warn!` and skips
  the group level (not an error).

**Fallback behaviour**:

- If the metadata repository is unreachable (App not installed, API error), the provider
  falls back to app-level as the effective top of the hierarchy; a `warn!` is emitted.
- Absent files at any optional level are not errors; that level is silently skipped.
- Present but invalid files (parse error or schema violation) are hard failures.

**Acceptance Criteria**:

- App-level config always loaded from `CONFIG_DIR/release-regent.toml` (required at startup).
- Global policy fetched from `{org}/.release-regent/global.toml` via GitHub API when
  the App is installed on the metadata repository.
- Group policy fetched from `{org}/.release-regent/groups/{group}.toml` when repo
  declares `group`; absence of the group file is a warn-and-skip, not an error.
- Repository dotfile fetched from `.release-regent.toml`; absence is not an error.
- Locked fields at global/group level cannot be overridden by lower levels; violation
  causes a `warn!`, not a failure.
- Template variables supported: `${version}`, `${version_tag}`, `${changelog}`,
  `${commit_count}`, `${date}`.
- Separate in-memory caches per level (global: 600 s TTL, group and repo: 300 s TTL).
  These are the normative TTL values; FR-8 references them.
- Parse or schema errors at any level fail the event; cache entry is evicted immediately.
- CLI fallback: when `LoadOptions.installation_id` is `None`, all GitHub-sourced levels
  are skipped; only app-level (local file) is used.

**Priority**: High
**Status**: 🚧 In Progress (see [ADR-007](../../adr/ADR-007-enterprise-config-hierarchy.md))

### FR-7: CLI Operations

**Requirement**: The system must provide command-line tools for testing and configuration.

**Details**:

- Initialize sample configuration files
- Simulate webhook processing locally
- Preview mode shows changes without execution
- Validate configuration files
- Test against real repositories safely

**Acceptance Criteria**:

- `rr init` generates sample configuration with documentation
- `rr run --event-file webhook.json` processes webhook locally
- `rr preview --version X.Y.Z` shows planned changes without execution
- `rr validate` checks configuration for errors
- CLI operations respect same configuration as runtime system

**Priority**: Medium
**Status**: ✅ Complete

### FR-8: Enterprise Configuration Governance

**Requirement**: The system must support organisation-level policy enforcement through
a metadata repository, allowing platform teams to set non-overridable defaults for all
repositories in an organisation.

**Details**:

- Metadata repository (`{org}/.release-regent`) holds global and group policy files.
- Platform teams manage the metadata repository through standard git workflows (PRs,
  branch protection, CODEOWNERS).
- Release Regent does not enforce authorship of changes to the metadata repository;
  this is delegated to GitHub branch protection rules.
- Repository groups allow shared policy for sets of related repositories without
  duplicating configuration in each repository.
- Policy locks allow platform teams to prevent individual repositories from changing
  specific settings (e.g. versioning strategy, release draft status).

**Acceptance Criteria**:

- Global policy changes in the metadata repository take effect within 10 minutes
  (600-second TTL, as defined in FR-6) without server restart.
- Group policy changes take effect within 5 minutes (300-second TTL, as defined in FR-6)
  without server restart.
- A repository can change its group membership by updating `group` in its dotfile;
  the change takes effect within 5 minutes of the dotfile being merged.
- An invalid metadata repository config (global or group) fails events for affected
  repositories with a clear error identifying the offending file and field.
- Locked fields in global policy cannot be overridden by group or repository config;
  violations cause `warn!` logs identifying the repository and field.
- `locked_fields` lists in repository dotfiles are silently ignored with `warn!`.
- Non-lockable fields (templates, notifications) in any `locked_fields` list are
  silently ignored with `warn!`.

**Priority**: High
**Status**: 🚧 In Progress (see [ADR-007](../../adr/ADR-007-enterprise-config-hierarchy.md))

### FR-9: Repository Scoping for Large Organizations

**Requirement**: The system must allow operators to restrict processing to a subset of
repositories independent of GitHub App installation scope, so that organisations forced
to install the App on all repositories (due to GitHub UI/API limitations on
per-repository installation selection) can still limit automation to an explicit subset.

**Details**:

- Repository allow-list supports case-insensitive glob-wildcard patterns matched
  against the full `owner/repo` string.
- Configurable via the `ALLOWED_REPOS` environment variable (comma-separated patterns)
  and/or the `allowed_repositories` top-level bootstrap key in
  `CONFIG_DIR/release-regent.toml`. If both are set, `ALLOWED_REPOS` takes precedence.
- A parallel repository **exclude-list** supports the same case-insensitive
  glob-wildcard pattern syntax, configurable via the `EXCLUDED_REPOS` environment
  variable and/or the `excluded_repositories` top-level bootstrap key, with the same
  env-var-wins precedence rule. The exclude-list lets an operator carve out exceptions
  from a broad allow-list glob (e.g. allow `myorg/*` but exclude
  `myorg/legacy-secrets`).
- An event is processed only if it matches the allow-list **and** does not match the
  exclude-list: `is_allowed = matches_any(allowed_repositories) &&
  !matches_any(excluded_repositories)`. A match on the exclude-list unconditionally
  overrides any match on the allow-list — there is no "most specific pattern wins"
  logic.
- Both settings are server bootstrap settings evaluated before any configuration level
  is loaded and before any GitHub API call is made for an event; neither is part of
  the five-level `ReleaseRegentConfig` merge hierarchy described in FR-6/FR-8.
- Applied in the webhook handler immediately after signature validation, before event
  conversion and before the event enters the processing pipeline.
- Omitting the allow-list setting defaults to acting on all repositories (backward
  compatible with pre-existing single-repo/small-org behaviour). An explicit empty
  allow-list denies all events (an operational kill switch).
- Omitting the exclude-list setting, or setting it to an explicit empty list, means
  **no exclusions** — this is not a special case; unlike the allow-list, an empty
  exclude-list is not a kill switch, it is simply the "nothing excluded" default.

**Acceptance Criteria**:

- Malformed glob patterns in either the allow-list or the exclude-list fail server
  startup with an error identifying the offending pattern.
- Events for non-matching or excluded repositories are dropped after signature
  validation with a `warn!` log identifying the repository and event ID; no
  configuration loading, version calculation, or GitHub API write operation occurs.
- Matching is case-insensitive for both lists (pattern and `owner/repo` are both
  lowercased before compilation/matching).
- The HTTP response returned to GitHub is unaffected by the allow-list/exclude-list
  outcome (fire-and-forget: the response reflects only signature validation, per the
  current implementation).

**Priority**: High
**Status**: ✅ Implemented — glob-pattern matching, the exclude-list, and file-based
configuration are all implemented and tested
(see [BA-66–BA-75](../testing/behavioral-assertions.md#repository-allow-list-assertions))

## Data Processing Requirements

### DR-1: Repository Information

**Requirement**: Extract and validate repository information from webhook payloads.

**Data Elements**:

- Repository owner and name
- Pull request number and merge status
- Base and head branch information
- Merge commit SHA
- Pull request author and reviewers

**Validation Rules**:

- Repository owner and name must be valid GitHub identifiers
- Pull request must be merged (not just closed)
- Merge commit SHA must be present for release creation
- Base branch must match configured main branch

### DR-2: Commit Data

**Requirement**: Process commit information for version calculation and changelog generation.

**Data Elements**:

- Commit SHA and author information
- Commit message with conventional format parsing
- Commit timestamp and parent relationships
- Files changed in commit (for scope detection)

**Processing Rules**:

- Parse conventional commit format: `type(scope): description`
- Extract breaking change indicators from message body
- Group commits by type for changelog organization
- Preserve original commit messages for audit trail

### DR-3: Version Information

**Requirement**: Manage semantic version data throughout the workflow.

**Data Elements**:

- Current version from latest release or tag
- Calculated next version based on commits
- Version components (major, minor, patch, pre-release)
- Version metadata (calculation method, override source)

**Validation Rules**:

- All versions must follow semantic versioning specification
- Next version must be higher than current version
- Pre-release versions must include appropriate identifiers
- `!set-version` overrides must specify a version strictly greater than the current released version
- `!release` bump-floor overrides raise the effective version to at least the specified bump kind;
  they never lower a version that conventional commits have already calculated to be higher

### DR-4: PR Comment Commands

**Requirement**: Accept and process version-override commands posted as PR comments.

**Recognised Commands**:

| Command | Effect |
|---------|--------|
| `!set-version X.Y.Z` | Only valid on the active release PR (head branch `release/v*`); pins the next release to exactly version `X.Y.Z` and invokes the release orchestrator immediately |
| `!release major` | Applies a minimum-bump floor label (`rr:override-major`) to the PR the comment was posted on; the floor is evaluated when that PR is merged |
| `!release minor` | Applies `rr:override-minor` to the commented-upon PR |
| `!release patch` | Applies `rr:override-patch` to the commented-upon PR |

**Processing Guards**:

- Commands are only processed when `VersioningConfig::allow_override = true`
- Commenter must have `Write`, `Maintain`, or `Admin` permission on the repository;
  commands from users with insufficient permission are rejected **silently** (no PR
  comment); the attempt is logged at `WARN` and counted as `insufficient_permission`
- Commands on closed or merged PRs are silently ignored and are never logged or counted as
  rejections, regardless of `allow_override`
- `!release` posted on the release PR (head branch `release/v*`, same-repository head,
  authored by the App's bot identity, the same definition as the `!set-version` guard) is
  rejected with a reply asking the commenter to post it on the feature PR; no label changes.
  A lookalike branch that fails the fork or author check is treated as a feature PR
- Every rejected command (reasons `insufficient_permission`, `invalid_syntax`,
  `wrong_pr_type`, `commands_disabled`, `invalid_version`) emits one `WARN` event
  (`repository`, `pr_number`, `actor`, `reason`) and increments the
  `release_regent.command.rejected` counter labelled by `reason`; a failed bot-login, PR or
  permission lookup propagates as an error and records nothing. The counter is a no-op
  until OpenTelemetry export is wired in (#210). See BA-76
- `!set-version` is only accepted when posted on the active release PR (head branch
  matching `release/v*`); if posted on any other open PR, a scope rejection comment is
  posted and the event is acknowledged without modifying any PR

**Persistence of `!release` overrides**:

- The override label is applied to the **commented-upon PR** (the feature PR), not to
  the release PR
- When a PR carrying an `rr:override-*` label is merged (`PullRequestMerged`), the
  floor is read from that PR and applied during orchestration
- If the PR is closed without merging, the label remains on the closed PR and is never
  consumed — it has no effect on future merges
- **When the release PR is merged** (head branch `release/v*`), all open PRs bearing
  `rr:override-*` labels have those labels removed and receive an informational comment
  explaining that the override was cleared because a release was published. Overrides are
  scoped to one release cycle; contributors must re-post `!release` if the intent still
  applies to the next release.
- Posting a new `!release` command on the same PR replaces the previous override label
- Operators may cancel an override early by manually removing the `rr:override-*` label
  from the feature PR in the GitHub UI

**Audit trail**:

- A **confirmation comment** is posted on the feature PR when an override label is
  recorded, explaining the intent and its scope
- An **audit comment** is posted on the **release PR** when a floor is actually applied
  during orchestration, identifying the source PR and explaining the version change
- A **cleanup comment** is posted on each open feature PR whose override label is cleared
  when a release PR merges, explaining that the override was scoped to the completed
  release cycle and instructing the contributor to re-post if still needed

**Validation Rules**:

- `!set-version` version string must be valid semver and strictly greater than the
  current released version (`>= 0.0.1` when no released version exists); `!set-version`
  must be posted on the release PR or it is rejected with a scope rejection comment
- `!release` bump kind must be one of `major`, `minor`, or `patch` (case-insensitive)

### DR-5: Override Floor Computation

**Requirement**: When a `rr:override-*` label is present on the merged PR, compute the
effective version as the maximum of the conventionally-calculated version and the floor
version.

**Computation**:

Given `current_version` (latest semver tag) and `calculated_version` (from conventional
commits on the merged PR):

- `rr:override-major` floor → `floor_version = current_version.next_major()`
- `rr:override-minor` floor → `floor_version = current_version.next_minor()`
- `rr:override-patch` floor → `floor_version = current_version.next_patch()`
- `effective_version = max(calculated_version, floor_version)`

**Precedence Rules**:

1. The floor is a minimum — it can never reduce a version that conventional commits have
   computed to be higher
2. `BREAKING CHANGE:` commits always produce a major increment regardless of floor
3. `!set-version` is restricted to the release PR: it invokes the orchestrator with a
   specific version immediately when posted on a `release/v*` branch PR; it is rejected
   with a scope rejection comment when posted on any other PR; any `rr:override-*`
   labels on other open PRs are unaffected and will still apply their floors when those
   PRs eventually merge

## Integration Requirements

### IR-1: GitHub API Integration

**Requirement**: Integrate with GitHub API for all repository operations.

**Capabilities**:

- Authenticate using GitHub App installation tokens
- Create, update, and search pull requests
- Create Git tags and GitHub releases
- Fetch commit history and repository information
- Handle API rate limits and retries

**Error Handling**:

- Exponential backoff for transient failures (max 5 retries)
- Circuit breaker for persistent API failures
- Rate limit respect with appropriate delays
- Clear error messages for API permission issues

### IR-2: Git Operations

**Requirement**: Perform Git operations for branch and tag management.

**Capabilities**:

- Create and update release branches
- Rename branches when versions change
- Create Git tags with proper metadata
- Handle branch conflicts and naming collisions
- Clean up branches after release creation

**Error Handling**:

- Fallback naming strategies for branch conflicts
- Graceful handling of missing merge commit SHAs
- Recovery from partial branch operations
- Validation of Git references before operations

## Performance Requirements

### PR-1: Processing Time

**Requirement**: Complete webhook processing within defined time limits.

**Targets**:

- Webhook to Release PR creation: <30 seconds
- Release PR merge to GitHub release: <30 seconds
- Configuration loading and validation: <5 seconds
- Version calculation from commits: <10 seconds

**Considerations**:

- Large repository commit history may affect performance
- GitHub API rate limits may introduce delays
- Serverless cold starts impact initial response time
- Network latency affects external system interactions

### PR-2: Concurrent Processing

**Requirement**: Handle concurrent webhook events safely without data corruption.

**Capabilities**:

- Sequential processing of events per repository
- Optimistic locking for GitHub API operations
- Correlation ID tracking across concurrent operations
- Race condition detection and resolution

**Error Handling**:

- Queue overflow protection with dead letter handling
- Duplicate event detection and deduplication
- Conflict resolution for version race conditions
- Graceful degradation under high load

## Error Handling Requirements

### EH-1: Transient Error Recovery

**Requirement**: Automatically recover from temporary failures.

**Retry Strategy**:

- Base delay: 100ms with exponential backoff
- Maximum delay: 30 seconds
- Jitter: ±25% random variation
- Maximum retries: 5 attempts
- Circuit breaker after consecutive failures

**Covered Scenarios**:

- GitHub API rate limiting
- Network connectivity issues
- Temporary authentication failures
- Webhook delivery retries

### EH-2: Permanent Error Handling

**Requirement**: Handle non-recoverable errors gracefully.

**Response Actions**:

- Log detailed error information with correlation ID
- Send notification if configured
- Skip processing and continue with next event
- Provide actionable error messages for users

**Covered Scenarios**:

- Invalid repository configuration
- Insufficient GitHub permissions
- Malformed webhook payloads
- Invalid semantic version specifications

### EH-3: Partial Failure Recovery

**Requirement**: Continue processing when non-critical operations fail.

**Recovery Strategies**:

- Release creation continues if branch cleanup fails
- Changelog generation continues with fallback for malformed commits
- PR updates continue if template rendering fails using defaults
- Version calculation continues if external strategy fails with fallback

**Priority Levels**:

- **Critical**: Webhook processing, version calculation, PR creation
- **Important**: Changelog generation, template rendering, error notifications
- **Optional**: Branch cleanup, external strategy integration, metrics collection
