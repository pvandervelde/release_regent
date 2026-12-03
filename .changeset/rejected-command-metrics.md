---
"release-regent-core": minor
---

Rejected PR comment commands are now logged and counted (#224). Each rejection emits one `WARN`
event with the message `command rejected` and the fields `repository`, `pr_number`, `actor` and
`reason`, and increments the OpenTelemetry counter `release_regent.command.rejected` with a
`reason` attribute of `insufficient_permission`, `invalid_syntax`, `wrong_pr_type`,
`commands_disabled` or `invalid_version`.

Only attempted commands (comment lines starting with `!set-version` or `!release`) are
recorded. The command word must be followed by whitespace or the end of the line, so text
such as `!releases`, `!releaseminor` or `!set-version1.0.0` is ignored (the last two were
previously accepted as commands). `invalid_syntax` and `commands_disabled` are recorded before
any permission check, so they include commenters without write access. Ordinary comments, comments from bot accounts, comments on PRs that are not open
(whatever `allow_override` is set to) and accepted commands are not. If the lookup of the App's
bot login, the PR or the commenter's permission fails, the error is returned so the event is
retried, and nothing is recorded.

Two user-visible behavior changes come with this:

- A command from a user without write access no longer gets a rejection comment on the PR. The
  attempt is only logged (`WARN`) and counted as `insufficient_permission`, so users without
  write access cannot make Release Regent post comments.
- `!release` posted on the release PR (head `release/v*`, same repository, authored by the App;
  the same definition as the `!set-version` guard) is now rejected with reason `wrong_pr_type`.
  Release Regent replies asking the user to post it on the feature PR, and no label changes.
  Lookalike branches that fail the fork or author checks are treated as feature PRs.

The counter uses the global OpenTelemetry meter, so it is a no-op until the host installs a
`MeterProvider`. The server does not install one yet (OpenTelemetry export wiring is tracked in
#210), so for now the log entries are the only visible record.

**Migration for library users:** the `context` field of every `CoreError` variant that carries
one changed type from `Option<ErrorContext>` to `Option<Box<ErrorContext>>`, to keep
`Result<_, CoreError>` small (clippy `result_large_err`). Code that constructs these variants
directly, or pattern-matches and reads `context`, must box the value (`Some(Box::new(ctx))`) or
use `as_deref()`. The helper constructors such as `CoreError::config_with_context` and the
`CoreError::context()` accessor keep their signatures. Because this is a breaking change to a
public type, `release-regent-core` is bumped as `minor`.
