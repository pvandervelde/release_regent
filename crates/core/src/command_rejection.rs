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
        // TDD stub: behaviour intentionally not implemented yet.
        unimplemented!()
    }
}

/// Records rejected-command counts.
#[derive(Debug, Clone)]
pub struct CommandRejectionMetrics {
    #[allow(dead_code)]
    counter: Counter<u64>,
}

impl CommandRejectionMetrics {
    /// Build the counter from an explicit meter.
    #[must_use]
    pub fn new(meter: &Meter) -> Self {
        // Construction only: lets default-constructed processors work while
        // the behaviour (`record`, `as_str`) is still a stub.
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
    pub fn record(&self, _reason: CommandRejectionReason) {
        let _ = KeyValue::new("reason", "");
        unimplemented!("TDD stub: CommandRejectionMetrics::record")
    }
}

#[cfg(test)]
#[path = "command_rejection_tests.rs"]
pub(crate) mod tests;
