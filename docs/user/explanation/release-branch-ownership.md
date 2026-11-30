---
title: Release branch ownership
description: Why Release Regent takes exclusive ownership of release/v* branches
---

# Release branch ownership

Release Regent takes **exclusive ownership** of any branch whose name matches the
`release/v*` pattern. This page explains what that means in practice and why the design works
this way.

## What exclusive ownership means

When Release Regent creates a `release/v1.2.0` branch, it is the only actor that should
push commits to, rename, or delete that branch. In particular:

- **Do not push commits** to a `release/v*` branch directly. Release Regent may overwrite or
  discard them when it next updates the release PR.
- **Do not delete the branch** manually while the release PR is open. Deleting it causes the
  PR to close and the release cycle to be lost.
- **Do not rename the branch** manually. Release Regent identifies the release PR by branch
  name pattern; renaming it breaks that identification.

If you need to change the version, use the [`!set-version` command](../reference/pr-commands.md)
on the release PR. Release Regent will handle the branch rename.

## Why this design?

### Simpler reasoning

When a branch is owned by exactly one actor, the state of that branch is predictable. There is
no ambiguity about who last updated it or whether a manual push was intentional.

### Conflict-free automation

Release Regent needs to be able to update release branches as new commits are merged to the
default branch. If developer commits could arrive on the release branch at any time, Release
Regent would need a merge strategy that could produce conflicts. Exclusive ownership sidesteps
the problem entirely.

### Deliberate release content

Part of the value of the release PR is that it captures a clean picture of what is going in the
release: the automatically generated changelog and the manifest file diffs. Commits pushed
directly to the release branch would appear in the merge without going through the version
calculation, which could produce incorrect changelogs or version numbers.

If you need a change to appear in the release, merge it to the default branch first. Release
Regent will pick it up and update the release PR.

## Branch protection settings

Release Regent does not need write access to the default branch. It updates its release PR by
writing to `release/v*` branches; it does not merge PRs or write to the default branch.

If your repository protects all branches, prefer exempting `release/v*` from the broad rule
and protecting those branches with a separate ruleset. Target the `release/v*` pattern,
configure **Restrict creations**, **Restrict updates**, and **Restrict deletions**, and add only
the Release Regent GitHub App identity to that ruleset's bypass list. These restrictions limit
branch lifecycle operations to the App; **Block force pushes** also prevents force-pushing
release branches outside the App identity. This lets the App manage release branches without
granting it authority over the default branch.

If tag rulesets restrict tag creation, allow the App identity to create the tags generated
for releases. The default tag pattern is `v*`; this follows the configured version prefix,
which may differ. The App requires **Contents: Read & write** for branch updates and tag
creation; see [the required App permissions](github-app-model.md#required-permissions).

Granting the App bypass permission on a rule that covers all branches should be a last resort.
GitHub applies that bypass to every branch in the rule's scope; it cannot be limited to a
branch pattern within that rule. The App could therefore push directly to the default branch
and bypass review in any repository that grants it, an authority Release Regent does not need.
Prefer the scoped `release/v*` ruleset instead.

## Pull requests from forks are never release PRs

A branch ruleset only applies to branches in the repository that owns the ruleset. A pull
request opened from a **fork** can use any head branch name, including `release/v9.0.0`, and
the ruleset on the base repository has no say over it. To make the ruleset described above a
sound way to secure the release path, Release Regent does not trust the branch name alone.

A pull request is only treated as a release PR when its head branch lives in the **base
repository**, that is, when `pull_request.head.repo.full_name` equals
`pull_request.base.repo.full_name` (compared case-insensitively). When the payload also
carries `head.repo.id` and `base.repo.id`, the numeric ids must be equal as well (an id of `0`
or any non-integer id is rejected as malformed), which also covers a repository that was deleted and recreated
under the same name. If either id is absent the comparison uses the full names alone. This
guarantee applies
everywhere Release Regent recognises a release PR:

- A merged fork PR on `release/v*` is handled as an ordinary merged PR. It never triggers
  tagging or a GitHub release.
- A fork PR on `release/v*` is never adopted as the "existing release PR", so it cannot block,
  suppress, or hijack the real release PR.
- A fork PR on `release/v*` gets the normal feature-PR status comment, not the release-PR one.
- `!set-version` is rejected on a fork PR.

The check fails closed: if the head repository is unknown (for example the fork was deleted,
so GitHub reports `head.repo` as `null`), the PR is not treated as a release PR.

The release automation itself repeats the check as defence in depth: the step that tags the
release, publishes it and deletes the branch refuses a payload whose head is not in the base
repository (or whose repository information is missing) with an invalid-input error, before
making any GitHub call.

Rejections are logged with the message
`Ignoring release branch pattern match: PR head is not in the base repository`, together with
the head ref and the reason. Routine rejections (for example PR activity events from forks
or the scan for an existing release PR) are logged at `info` level. A merged fork PR on a
release branch, and a refusal by the release automation, are logged at `warn` level.

The check is based on repository identity rather than the `fork` flag, because a base
repository that is itself a fork of another repository must still be able to run its own
release PRs.

## Only pull requests authored by the App are release PRs

Release Regent creates every release PR itself, through its GitHub App. The PR is therefore
authored by the App's bot identity, `{app-slug}[bot]` (for example `release-regent[bot]`). A
pull request that merely carries a `release/v*` head branch, but was opened by a person or
by another app, is not a release PR. This is defence in depth next to the same-repository check
above: it stops a collaborator with write access from pushing a `release/v9.0.0` branch,
opening a PR from it and having Release Regent tag and publish it.

The author is compared with `pull_request.user.login` (ASCII case-insensitive, exact match).
Release Regent learns its own login by calling `GET /app` with its App JWT and appending
`[bot]` to the returned `slug`. That endpoint needs no extra permission, but the App must be
able to call it. The check fails closed: a missing or empty author login, or a failed lookup
of the App's own login, means the PR is not treated as a release PR (a failed lookup is
reported as an error so the event can be retried).

The check is applied where Release Regent acts on, or adopts, a release PR:

- The step that tags the release, publishes it and deletes the branch, and the handler for a
  merged release PR, refuse a payload not authored by the App with an invalid-input error
  before making any change. The error text does not include the logins.
- A PR not authored by the App is never adopted as the "existing release PR".
- `!set-version` is rejected on a PR not authored by the App.

The PR status comment, the "release already queued" annotation on feature PR comments, the
routing of merged pull requests and the post-merge comment refresh apply the same rule: a PR
on a `release/v*` branch that was not authored by the App is handled as an ordinary feature
PR. If the App's own login cannot be looked up, the event fails (and can be retried) instead
of guessing. The one exception is the "release already queued" annotation, which is advisory:
if the login cannot be looked up it is simply omitted (a warning is logged) and the rest of
the status comment is still posted. The login is cached after the first successful lookup, so
this costs at most one extra `GET /app` request per process.

## What happens to the branch after the release

After the release PR is merged and the GitHub release is published, Release Regent
**deletes the `release/v*` branch**. This is intentional. The branch served its purpose
as a staging area for the release; the release itself is preserved as a tag and GitHub
release. Keeping the branch would add noise to the repository's branch list.

---

## Related reading

- [The release workflow](release-workflow.md)
- [Override the version](../how-to/releases/override-version.md)
- [Recover from a failed release](../how-to/releases/recover-failed-release.md)
