# Workflow State — Verify release PR author (GH #223)

## Task
**ID:** #223
**Domain:** Backend (Rust)
**Criticality:** api-boundary / security-sensitive
**Branch:** feat/verify-pr-author (given by caller)
**Current Phase:** GREEN

## Standards
- Rust, cargo test; production quality, no TODOs; full rustdoc; LF line endings
- Conventional commits `type(scope): subject (#223)`; changeset in .changeset/
- Follow patterns of prior #222 work (release_automator.rs head-repo check)

## Design (Tech Lead decision)
- New trait method GitHubOperations::get_app_bot_login(&self) -> CoreResult<String>: GET /app as app (JWT), returns "{slug}[bot]". Impl in github_client; mock in crates/testing (default "release-regent[bot]", configurable, error injectable).
- Pure fns in release_automator.rs: AuthorRejection enum + release_pr_author_rejection(pr:&PullRequest, expected:&str) and payload_release_pr_author_rejection(payload, expected) using pull_request.user.login (case-insensitive), fail closed on missing/empty.
- Enforce in: ReleaseAutomator::automate, handle_release_pr_merged (invalid_input error, before config/GitHub mutation, FORK_PAYLOAD_REJECTED-style constant), orchestrator search_for_existing_release_pr, set-version guard. Failure fetching bot login fails closed.
- Existing fixtures/builders/sample payloads must be updated so authors = mock bot login.
- Docs: release-branch-ownership.md, cli.md note, changeset.

## Existing Work

## Blocking Issues
None

### RED - complete
- Commit: 222889a; ~121 tests + 7 proptests; 70 failing as expected
- Spec gaps: orchestrator/set-version lookup error => fail closed (Err); AUTHOR_PAYLOAD_REJECTED const distinct from fork text, no logins; lookup errors propagate unchanged; AuthorRejection Display names both logins for ForeignAuthor (<120 chars single line for Missing)
