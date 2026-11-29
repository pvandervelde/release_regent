# Workflow State — Verify release PR author (GH #223)

## Task
**ID:** #223
**Domain:** Backend (Rust)
**Criticality:** api-boundary / security-sensitive
**Branch:** feat/verify-pr-author (given by caller)
**Current Phase:** DONE (branch not pushed, PR not opened)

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

### GREEN - complete
- Commits: be60abc (github_client get_app_bot_login), c494a06 (core enforcement), ce58434 (docs + changeset), 8eb36be (rustfmt)

### REFACTOR - complete
- Verdict: CLEAN; no extractions (shared compare_author already; guard repetition is deliberate defence in depth, mirrors #222). No docs/catalog.md in repo.

### AUDIT - complete
- Mutation (cargo mutants --in-diff): 14/15 viable caught (93.3%); survivor handle_set_version `||`->`&&` killed (8001b6e); function re-run 100%
- Fuzz: cargo-fuzz not used; 6 proptests added (30a039d), 13 in author_rejection::props, no panics/accepts
- Kani: N/A

### SECURITY - complete
- Critical 0, High 0, Medium 1 (non-gated release-PR classification in lib.rs: status comment/queued-version/route; no mutation bypass; open), Low 3 (uncached GET /app, verbatim /app error body, info-level foreign PR log)
- cargo audit: pre-existing curve25519-dalek RUSTSEC-2026-0620 (unrelated, no dep diff)

### DOCUMENT - complete (in ce58434; doc-writer pass skipped, docs complete)
- release-branch-ownership.md, cli.md, .changeset/verify-release-pr-author.md

### VERIFY - complete
- Verdict: CONDITIONAL PASS; only gap was CRLF->LF rewrite of crates/testing/src/mocks/github_operations_tests.rs, restored (23782f3; diff vs master +111/-0)
- Pre-existing: clippy -D warnings in release-regent-core fails identically on master (28 result_large_err + 1 collapsible_match)

### SECURITY M1 follow-up - complete
- Fixed: status comment, queued-release annotation, merged-PR route and batch refresh now require the bot author (helper bot_authored_release_prs; bot login resolved at most once per classification; fail closed). Commits: tests 241600e, fixtures 3b120fd, fix d644b13, docs 3975e7f.
- cargo test --workspace: 1305 passed, 0 failed, 22 ignored; cargo fmt --check clean
- Push / PR: not yet done (push was blocked by the permission system; awaiting user)
