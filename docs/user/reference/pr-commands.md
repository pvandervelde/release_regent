---
title: PR comment commands
description: Syntax and permissions for the !set-version and !release comment commands
---

# PR comment commands

PR comment commands let authorised team members override Release Regent's automatic version
calculation by posting a specially formatted comment on a pull request. No configuration file
edits or Git operations are required.

## Disabling commands

Commands are enabled by default. To disable them, set `allow_override = false` in
`.release-regent.toml`:

```toml
[versioning]
allow_override = false
```

## Permissions

The GitHub user posting the command must have **Write** or higher access to the repository.
If a user with less access posts a command, Release Regent takes no action and posts **no
reply** on the PR. The attempt is only logged and counted (see [Audit trail](#audit-trail)).

---

The command word must be followed by a space or the end of the line. Text such as `!releases` or
`!releaseminor` is treated as an ordinary comment.

`invalid_syntax` and `commands_disabled` rejections are recorded before the permission check, so
they include comments from users without write access.

## `!set-version`

Set an exact version on a release PR.

### Syntax

```
!set-version <VERSION>
```

`<VERSION>` must be a valid semantic version, optionally with a pre-release identifier.

### Valid examples

```
!set-version 2.0.0
!set-version 1.3.0
!set-version 2.0.0-beta.1
!set-version 0.1.0-rc.2
```

### What it does

When Release Regent receives this command on a **release PR**:

1. Updates the PR title to reflect the new version.
2. Renames the release branch from `release/v<old>` to `release/v<new>`. If the new branch
   name already exists, a timestamp suffix (`-20250506T143052Z`) is appended.
3. Updates the changelog heading to the new version.

### Scope

Only works on release PRs (PRs whose head branch matches the `release/v*` pattern). Posting
this command on any other PR makes Release Regent reply that `!set-version` must be posted on
the active release PR; nothing is changed.

### Rejected below an outstanding override floor

If an `rr:override-*` label is still outstanding on a merged PR in the current release cycle,
`!set-version` is rejected when `<VERSION>` is lower than the floor that label requires. The
rejection comment names the required minimum version, the PR the override came from, and what
to do instead — pin to the floor version or higher, or remove the override label first:

> ❌ **Release Regent**: `!set-version 1.3.0` was rejected — an `rr:override-major` label is
> outstanding on PR #55, which requires the release version to be at least `2.0.0`. Use
> `!set-version 2.0.0` or higher, or remove the `!release major` override first.

If `<VERSION>` satisfies or exceeds the override floor, the command proceeds as normal.

---

## `!release`

Raise the version floor on a feature PR.

### Syntax

```
!release <LEVEL>
```

`<LEVEL>` is one of: `major`, `minor`, `patch`.

### Valid examples

```
!release major
!release minor
!release patch
```

### What it does

When Release Regent receives this command on a **regular (non-release) PR**:

1. Stores the requested bump level as a GitHub label on the PR.
2. When the PR is merged, the stored level acts as a **floor** during version calculation —
   the calculated bump will be at least `<LEVEL>`, even if commits alone would produce a
   smaller bump.
3. The label is consumed when the labelled PR itself merges. It does not affect future release
   cycles.

### Scope

Only works on regular (non-release) PRs. Posting this command on the release PR is rejected:
Release Regent replies asking you to post it on the feature PR whose merge should raise the
version floor, and no label is changed. A PR counts as the release PR when its head branch
matches `release/v*`, it comes from the same repository, and it was authored by the Release
Regent GitHub App. A PR with a lookalike branch name that fails these checks is treated as a
regular PR.

### Outstanding overrides survive later merges

The labelled PR does not need to be the one that triggers the release PR update. If a different
feature PR merges first without carrying its own override label, Release Regent scans the
commit history for the current release cycle and still applies the highest outstanding
`rr:override-*` label it finds as the floor. This also applies when the release PR was deleted
before merging and a new one is created by that later merge — the outstanding override is still
honored rather than being silently dropped.

---

## Error handling

A rejected command never changes the PR. Whether you see a reply on the PR depends on why the
command was rejected:

| Situation | Reason code | Reply posted on the PR? |
| --- | --- | --- |
| Malformed command, e.g. `!set-version not-a-version` or `!release massive` | `invalid_syntax` | No. The command is only logged and counted. |
| Poster lacks write access | `insufficient_permission` | No. The command is only logged and counted, so users without write access cannot make Release Regent post comments. |
| `!set-version` posted on a PR that is not the release PR | `wrong_pr_type` | Yes, asking you to re-post on the release PR. |
| `!release` posted on the release PR | `wrong_pr_type` | Yes, asking you to post it on the feature PR. |
| `!set-version` version is not strictly greater than the current release, is below `0.0.1`, or is below an outstanding `rr:override-*` floor (see [Rejected below an outstanding override floor](#rejected-below-an-outstanding-override-floor)) | `invalid_version` | Yes, explaining the constraint. |
| Commands are disabled (`allow_override = false`) | `commands_disabled` | No. |

Because malformed commands and commands from users without write access get no reply, they
appear to do nothing on the PR. Check the server logs (see below) if a command seems to have
been ignored.

---

## Audit trail

Every command that Release Regent processes is recorded in the server logs with the repository,
PR number, user, and the action taken. This provides an audit trail for compliance and
debugging purposes.

### Rejected commands

Every rejected command is logged at `WARN` level with the message `command rejected` and these
fields:

| Field | Description |
| --- | --- |
| `repository` | The repository, as `owner/name` |
| `pr_number` | The pull request number |
| `actor` | The GitHub login of the user who posted the command |
| `reason` | One of the reason codes below |

Each rejection is also counted by the OpenTelemetry counter `release_regent.command.rejected`,
which carries a single attribute, `reason`:

| `reason` | Meaning |
| --- | --- |
| `insufficient_permission` | The poster does not have write access or above |
| `invalid_syntax` | The comment has a line starting with `!set-version` or `!release` that is not a valid command |
| `wrong_pr_type` | `!set-version` was posted on a PR that is not the release PR, or `!release` was posted on the release PR |
| `commands_disabled` | A command was attempted while `allow_override = false` |
| `invalid_version` | `!set-version` was given a version that is not greater than the current release, is below `0.0.1`, or is below an outstanding override floor |

Only attempted commands are recorded, meaning comments with a line starting with `!set-version`
or `!release`. Ordinary comments, comments from bot accounts, comments on closed or merged PRs
(whatever the value of `allow_override`), and accepted commands are not logged or counted as
rejections. If Release Regent cannot look up the PR, its own bot identity or the poster's
permission, the event fails and is retried, and nothing is recorded for that attempt.

> **Metric availability:** the counter is created on the global OpenTelemetry meter. It is a
> no-op until the host process installs an OpenTelemetry `MeterProvider`, and the Release
> Regent server does not install one yet (OpenTelemetry export wiring is tracked in
> [#210](https://github.com/pvandervelde/release_regent/issues/210)). Until then, the `WARN`
> log entries are the only record of rejected commands; the metric is not exported anywhere.
