//! Tests for [`CommandRejectionReason`] and [`CommandRejectionMetrics`] (#224).
//!
//! Metrics are asserted against a LOCAL `SdkMeterProvider` with an in-memory
//! exporter so tests never touch (or race on) the global meter provider.

use super::*;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_sdk::metrics::{
    data::{AggregatedMetrics, MetricData},
    InMemoryMetricExporter, PeriodicReader, SdkMeterProvider,
};
use std::collections::BTreeMap;

const ALL_REASONS: [CommandRejectionReason; 5] = [
    CommandRejectionReason::InsufficientPermission,
    CommandRejectionReason::InvalidSyntax,
    CommandRejectionReason::WrongPrType,
    CommandRejectionReason::CommandsDisabled,
    CommandRejectionReason::InvalidVersion,
];

/// Isolated in-memory metrics pipeline shared with the processor tests.
pub(crate) struct MetricsHarness {
    provider: SdkMeterProvider,
    exporter: InMemoryMetricExporter,
}

impl MetricsHarness {
    pub(crate) fn new() -> Self {
        let exporter = InMemoryMetricExporter::default();
        let reader = PeriodicReader::builder(exporter.clone()).build();
        let provider = SdkMeterProvider::builder().with_reader(reader).build();
        Self { provider, exporter }
    }

    /// A metrics recorder bound to this harness's private provider.
    pub(crate) fn metrics(&self) -> CommandRejectionMetrics {
        CommandRejectionMetrics::new(&self.provider.meter("release_regent_test"))
    }

    /// Flush and return cumulative counter value per `reason` attribute value
    /// for the `release_regent.command.rejected` metric.
    pub(crate) fn counts(&self) -> BTreeMap<String, u64> {
        self.provider.force_flush().expect("flush must succeed");
        let finished = self
            .exporter
            .get_finished_metrics()
            .expect("read exported metrics");
        let mut out = BTreeMap::new();
        let Some(latest) = finished.last() else {
            return out;
        };
        for scope in latest.scope_metrics() {
            for metric in scope.metrics() {
                if metric.name() != COMMAND_REJECTED_METRIC {
                    continue;
                }
                if let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() {
                    for point in sum.data_points() {
                        let reason = point
                            .attributes()
                            .find(|kv| kv.key.as_str() == "reason")
                            .map(|kv| kv.value.to_string())
                            .expect("every data point must carry a `reason` attribute");
                        *out.entry(reason).or_insert(0) += point.value();
                    }
                }
            }
        }
        out
    }

    pub(crate) fn total(&self) -> u64 {
        self.counts().values().sum()
    }
}

// ── CommandRejectionReason::as_str ───────────────────────────────────────────

#[test]
fn test_as_str_insufficient_permission_returns_stable_label() {
    assert_eq!(
        CommandRejectionReason::InsufficientPermission.as_str(),
        "insufficient_permission"
    );
}

#[test]
fn test_as_str_invalid_syntax_returns_stable_label() {
    assert_eq!(
        CommandRejectionReason::InvalidSyntax.as_str(),
        "invalid_syntax"
    );
}

#[test]
fn test_as_str_wrong_pr_type_returns_stable_label() {
    assert_eq!(
        CommandRejectionReason::WrongPrType.as_str(),
        "wrong_pr_type"
    );
}

#[test]
fn test_as_str_commands_disabled_returns_stable_label() {
    assert_eq!(
        CommandRejectionReason::CommandsDisabled.as_str(),
        "commands_disabled"
    );
}

#[test]
fn test_as_str_invalid_version_returns_stable_label() {
    assert_eq!(
        CommandRejectionReason::InvalidVersion.as_str(),
        "invalid_version"
    );
}

#[test]
fn test_as_str_all_reasons_are_pairwise_distinct() {
    let labels: std::collections::BTreeSet<_> = ALL_REASONS.iter().map(|r| r.as_str()).collect();
    assert_eq!(labels.len(), ALL_REASONS.len());
}

#[test]
fn test_metric_name_constant_matches_specified_name() {
    assert_eq!(COMMAND_REJECTED_METRIC, "release_regent.command.rejected");
}

// ── CommandRejectionMetrics::record ──────────────────────────────────────────

#[test]
fn test_record_single_rejection_increments_matching_reason_by_one() {
    let h = MetricsHarness::new();
    h.metrics().record(CommandRejectionReason::WrongPrType);
    assert_eq!(h.counts().get("wrong_pr_type"), Some(&1));
}

#[test]
fn test_record_single_rejection_does_not_touch_other_reasons() {
    let h = MetricsHarness::new();
    h.metrics().record(CommandRejectionReason::WrongPrType);
    assert_eq!(h.counts().len(), 1, "only one reason series expected");
}

#[test]
fn test_record_same_reason_twice_accumulates_to_two() {
    let h = MetricsHarness::new();
    let m = h.metrics();
    m.record(CommandRejectionReason::InvalidSyntax);
    m.record(CommandRejectionReason::InvalidSyntax);
    assert_eq!(h.counts().get("invalid_syntax"), Some(&2));
}

#[test]
fn test_record_each_reason_gets_its_own_series() {
    let h = MetricsHarness::new();
    let m = h.metrics();
    for reason in ALL_REASONS {
        m.record(reason);
    }
    let counts = h.counts();
    for reason in ALL_REASONS {
        assert_eq!(
            counts.get(reason.as_str()),
            Some(&1),
            "reason {} must have exactly one count",
            reason.as_str()
        );
    }
}

#[test]
fn test_record_distinct_counts_per_reason_are_not_conflated() {
    let h = MetricsHarness::new();
    let m = h.metrics();
    m.record(CommandRejectionReason::InvalidVersion);
    m.record(CommandRejectionReason::InvalidVersion);
    m.record(CommandRejectionReason::InvalidVersion);
    m.record(CommandRejectionReason::CommandsDisabled);
    let counts = h.counts();
    assert_eq!(counts.get("invalid_version"), Some(&3));
    assert_eq!(counts.get("commands_disabled"), Some(&1));
}

#[test]
fn test_record_without_calls_reports_no_rejections() {
    let h = MetricsHarness::new();
    let _m = h.metrics();
    assert_eq!(h.total(), 0);
}

#[test]
fn test_record_on_one_harness_is_isolated_from_another() {
    let a = MetricsHarness::new();
    let b = MetricsHarness::new();
    a.metrics().record(CommandRejectionReason::InvalidSyntax);
    assert_eq!(b.total(), 0);
}

#[test]
fn test_from_global_record_does_not_panic_without_installed_provider() {
    CommandRejectionMetrics::from_global().record(CommandRejectionReason::InvalidSyntax);
}

// ── Property tests ───────────────────────────────────────────────────────────

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn any_reason() -> impl Strategy<Value = CommandRejectionReason> {
        (0..ALL_REASONS.len()).prop_map(|i| ALL_REASONS[i])
    }

    proptest! {
        /// Counter totals equal the number of record calls, per reason and overall.
        #[test]
        fn prop_record_counts_match_number_of_calls_per_reason(
            reasons in proptest::collection::vec(any_reason(), 0..40)
        ) {
            let h = MetricsHarness::new();
            let m = h.metrics();
            for r in &reasons {
                m.record(*r);
            }
            let counts = h.counts();
            for candidate in ALL_REASONS {
                let expected = reasons.iter().filter(|r| **r == candidate).count() as u64;
                prop_assert_eq!(counts.get(candidate.as_str()).copied().unwrap_or(0), expected);
            }
            prop_assert_eq!(h.total(), reasons.len() as u64);
        }
    }
}
