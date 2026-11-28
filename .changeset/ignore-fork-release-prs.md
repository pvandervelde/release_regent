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
existing-release-PR lookup, and `!set-version`) and each rejection is logged at `warn` level.
The check fails closed when the head repository is unknown (for example a deleted fork).
No configuration is required.
