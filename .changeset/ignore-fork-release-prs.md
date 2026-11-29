---
"release-regent-core": patch
"release-regent-server": patch
---

A pull request is now treated as a release PR only when its head branch is in the base
repository (`pull_request.head.repo.full_name` equals `pull_request.base.repo.full_name`),
in addition to matching the `release/v*` branch pattern.

Previously a pull request opened from a fork with a head ref such as `release/v9.0.0` could
match the pattern. Because branch rulesets only apply to the repository that owns them, this
bypassed any ruleset restricting who may create `release/v*` branches. Fork-origin PRs are
now ignored when evaluating the release-PR pattern (merged-PR routing, PR status comments,
existing-release-PR lookup, and `!set-version`). The check fails closed when the head
repository is unknown (for example a deleted fork). No configuration is required.

The check is also enforced as defence in depth at the start of `ReleaseAutomator::automate`
and the `ReleasePrMerged` handler, which now return an invalid-input error for a fork,
unknown-repository or mismatching payload before any tag, release or branch deletion. When
both `head.repo.id` and `base.repo.id` are present they must also be equal (an id of `0`, or
any `id` that is present but not a positive integer, is rejected as malformed); otherwise the comparison falls back to the repository full names. Routine
per-event rejections are logged at `info` level; `warn` is reserved for a merged fork PR on a
release branch and the automator/handler refusals. The `rr` sample webhook now carries
same-repository `head.repo` and `base.repo` information.

**Note for custom event sources:** payloads that do not come straight from GitHub (for example
files passed to the `rr` CLI) must include `pull_request.head.repo.full_name` and
`pull_request.base.repo.full_name`. A `release/v*` payload without them is no longer treated as
a release PR. See the CLI reference for details.
