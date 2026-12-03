//! Rejected PR comment command observability (issue #224).
//!
//! Defines the closed set of reasons for which a PR comment command can be
//! rejected, and a counter metric (`release_regent.command.rejected`) labelled
//! by that reason.

use opentelemetry::{
    metrics::{Counter, Meter},
    KeyValue,
};

/// Name of the counter metric incremented once per rejected command.
pub const COMMAND_REJECTED_METRIC: &str = "release_regent.command.rejected";

/// Why a PR comment command was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandRejectionReason {
    /// The commenter lacks write access.
    InsufficientPermission,
    /// The comment looked like a command but could not be parsed.
    InvalidSyntax,
    /// `!set-version` was posted on a PR that is not the release PR.
    WrongPrType,
    /// A command was posted while `allow_override` is disabled.
    CommandsDisabled,
    /// The pinned version failed validation.
    InvalidVersion,
}

impl CommandRejectionReason {
    /// Stable label value used for logs and the metric `reason` attribute.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InsufficientPermission => "insufficient_permission",
            Self::InvalidSyntax => "invalid_syntax",
            Self::WrongPrType => "wrong_pr_type",
            Self::CommandsDisabled => "commands_disabled",
            Self::InvalidVersion => "invalid_version",
        }
    }
}

/// Records rejected-command counts.
#[derive(Debug, Clone)]
pub struct CommandRejectionMetrics {
    counter: Counter<u64>,
}

impl CommandRejectionMetrics {
    /// Build the counter from an explicit meter.
    #[must_use]
    pub fn new(meter: &Meter) -> Self {
        Self {
            counter: meter.u64_counter(COMMAND_REJECTED_METRIC).build(),
        }
    }

    /// Build the counter from the global `release_regent` meter.
    #[must_use]
    pub fn from_global() -> Self {
        Self::new(&opentelemetry::global::meter("release_regent"))
    }

    /// Add one to the counter with the `reason` attribute.
    pub fn record(&self, reason: CommandRejectionReason) {
        self.counter
            .add(1, &[KeyValue::new("reason", reason.as_str())]);
    }
}

#[cfg(test)]
#[path = "command_rejection_tests.rs"]
pub(crate) mod tests;
