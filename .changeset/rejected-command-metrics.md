---
"release-regent-core": minor
---

Rejected PR comment commands are now logged and counted (#224). Each rejection emits one `WARN`
event with the message `command rejected` and the fields `repository`, `pr_number`, `actor` and
`reason`, and increments the OpenTelemetry counter `release_regent.command.rejected` with a
`reason` attribute of `insufficient_permission`, `invalid_syntax`, `wrong_pr_type`,
`commands_disabled` or `invalid_version`.

Only attempted commands (comment lines starting with `!set-version` or `!release`) are
recorded; ordinary comments, comments from bot accounts, comments on PRs that are not open and
accepted commands are not. User-facing behaviour is unchanged.

The counter uses the global OpenTelemetry meter, so it is a no-op until the host installs a
`MeterProvider`. The server does not install one yet, so for now the log entries are the only
visible record.
