---
"release-regent-core": minor
"release-regent-github-client": minor
"release-regent-server": patch
---

A pull request is now treated as a release PR only when it was authored by the App's own bot
identity (`pull_request.user.login` equals `{app-slug}[bot]`, compared ASCII
case-insensitively), in addition to matching the `release/v*` branch pattern and being
opened from the base repository.

Previously anyone able to push a `release/v*` branch to the base repository could open a PR
from it and have Release Regent tag and publish it once merged. The author is now verified
before a merged release PR is acted on (`ReleaseAutomator::automate` and the `ReleasePrMerged`
handler return an invalid-input error before any tag, release or branch deletion), when
adopting an existing release PR, and for `!set-version`. The check fails closed: a missing or
empty author login, or a failed lookup of the App's own login, is never treated as a release
PR (a failed lookup is returned as an error so the event can be retried). The same rule
applies to the PR status comment, the "release already queued" annotation, merged-PR routing
and the post-merge comment refresh, so a human-authored `release/v*` PR is handled as an
ordinary feature PR. The "release already queued" annotation is advisory: if the App's login
cannot be looked up it is omitted (with a warning) instead of failing the event.

Release Regent looks up its own login with `GET /app` (App JWT), which needs no additional
permission. The login is cached after the first successful lookup (failures are never
cached). No configuration is required.

**Note for implementors of `GitHubOperations`:** the trait has a new required method,
`get_app_bot_login`, returning `"{app-slug}[bot]"`. Because this is a breaking addition to a
public trait, `release-regent-core` and `release-regent-github-client` are bumped as `minor`;
`release-regent-server` only picks up test fixture changes and is a `patch`.

**Note for custom event sources:** payloads that do not come straight from GitHub (for example
files passed to the `rr` CLI) must include `pull_request.user.login` set to the bot's login.
See the CLI reference for details.
