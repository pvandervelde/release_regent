use super::*;
use crate::traits::git_operations::{GitTag, GitTagType};

#[test]
fn test_initial_version_calculation() {
    let calculator = VersionCalculator::new(None);
    let commits = vec![ConventionalCommit {
        commit_type: "feat".to_string(),
        scope: None,
        description: "initial feature".to_string(),
        breaking_change: false,
        message: "feat: initial feature".to_string(),
        sha: "abc123".to_string(),
    }];

    let version = calculator.calculate_next_version(&commits).unwrap();
    assert_eq!(version.major, 0);
    assert_eq!(version.minor, 2); // 0.1.0 -> 0.2.0 for minor bump
    assert_eq!(version.patch, 0);
}

#[test]
fn test_parse_invalid_version() {
    let result = VersionCalculator::parse_version("invalid");
    assert!(result.is_err());
}

#[test]
fn test_parse_simple_version() {
    let version = VersionCalculator::parse_version("1.2.3").unwrap();
    assert_eq!(version.major, 1);
    assert_eq!(version.minor, 2);
    assert_eq!(version.patch, 3);
}

#[test]
fn test_parse_version_with_prefix() {
    let version = VersionCalculator::parse_version("v1.2.3").unwrap();
    assert_eq!(version.major, 1);
    assert_eq!(version.minor, 2);
    assert_eq!(version.patch, 3);
}

#[test]
fn test_semantic_version_display() {
    let version = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: None,
        build: None,
    };
    assert_eq!(version.to_string(), "1.2.3");
}

#[test]
fn test_semantic_version_display_full() {
    let version = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: Some("beta.2".to_string()),
        build: Some("build.123".to_string()),
    };
    assert_eq!(version.to_string(), "1.2.3-beta.2+build.123");
}

#[test]
fn test_semantic_version_display_with_build() {
    let version = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: None,
        build: Some("20220101".to_string()),
    };
    assert_eq!(version.to_string(), "1.2.3+20220101");
}

#[test]
fn test_semantic_version_display_with_prerelease() {
    let version = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: Some("alpha.1".to_string()),
        build: None,
    };
    assert_eq!(version.to_string(), "1.2.3-alpha.1");
}

#[test]
fn test_version_bump_application() {
    let base = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: None,
        build: None,
    };

    // Major bump
    let major_result = VersionCalculator::apply_version_bump(&base, &VersionBump::Major);
    assert_eq!(major_result.major, 2);
    assert_eq!(major_result.minor, 0);
    assert_eq!(major_result.patch, 0);

    // Minor bump
    let minor_result = VersionCalculator::apply_version_bump(&base, &VersionBump::Minor);
    assert_eq!(minor_result.major, 1);
    assert_eq!(minor_result.minor, 3);
    assert_eq!(minor_result.patch, 0);

    // Patch bump
    let patch_result = VersionCalculator::apply_version_bump(&base, &VersionBump::Patch);
    assert_eq!(patch_result.major, 1);
    assert_eq!(patch_result.minor, 2);
    assert_eq!(patch_result.patch, 4);

    // No bump
    let none_result = VersionCalculator::apply_version_bump(&base, &VersionBump::None);
    assert_eq!(none_result, base);
}

#[test]
fn test_version_bump_major_on_pre_one_zero_bumps_minor() {
    // When major == 0 a breaking-change bump should increment minor, not major,
    // so the project stays in pre-1.0 development (semver §4 / §11).
    let pre_release_base = SemanticVersion {
        major: 0,
        minor: 2,
        patch: 0,
        prerelease: None,
        build: None,
    };

    let result = VersionCalculator::apply_version_bump(&pre_release_base, &VersionBump::Major);
    assert_eq!(result.major, 0, "major must stay 0 in pre-1.0 mode");
    assert_eq!(
        result.minor, 3,
        "minor must be incremented for breaking change on 0.x"
    );
    assert_eq!(result.patch, 0);

    // From 0.1.0 (the default initial version when no tags exist)
    let initial = SemanticVersion {
        major: 0,
        minor: 1,
        patch: 0,
        prerelease: None,
        build: None,
    };
    let from_initial = VersionCalculator::apply_version_bump(&initial, &VersionBump::Major);
    assert_eq!(from_initial.major, 0);
    assert_eq!(
        from_initial.minor, 2,
        "0.1.0 + breaking change -> 0.2.0, not 1.0.0"
    );
    assert_eq!(from_initial.patch, 0);
}

#[test]
fn test_initial_version_with_breaking_change_stays_pre_one_zero() {
    // No prior tag → starts from 0.1.0; a breaking-change commit must yield 0.2.0.
    let calculator = VersionCalculator::new(None);
    let commits = vec![ConventionalCommit {
        commit_type: "feat".to_string(),
        scope: None,
        description: "rename endpoint".to_string(),
        breaking_change: true,
        message: "feat!: rename endpoint".to_string(),
        sha: "deadbeef".to_string(),
    }];

    let version = calculator.calculate_next_version(&commits).unwrap();
    assert_eq!(
        version.major, 0,
        "should stay on 0.x for initial breaking change"
    );
    assert_eq!(version.minor, 2, "0.1.0 + breaking change -> 0.2.0");
    assert_eq!(version.patch, 0);
}

#[test]
fn test_version_bump_determination() {
    // Test breaking change
    let breaking_commits = vec![ConventionalCommit {
        commit_type: "feat".to_string(),
        scope: None,
        description: "add new feature".to_string(),
        breaking_change: true,
        message: "feat: add new feature\n\nBREAKING CHANGE: API changed".to_string(),
        sha: "abc123".to_string(),
    }];
    assert_eq!(
        VersionCalculator::determine_version_bump(&breaking_commits),
        VersionBump::Major
    );

    // Test feature
    let feature_commits = vec![ConventionalCommit {
        commit_type: "feat".to_string(),
        scope: None,
        description: "add new feature".to_string(),
        breaking_change: false,
        message: "feat: add new feature".to_string(),
        sha: "def456".to_string(),
    }];
    assert_eq!(
        VersionCalculator::determine_version_bump(&feature_commits),
        VersionBump::Minor
    );

    // Test fix
    let fix_commits = vec![ConventionalCommit {
        commit_type: "fix".to_string(),
        scope: None,
        description: "fix bug".to_string(),
        breaking_change: false,
        message: "fix: fix bug".to_string(),
        sha: "ghi789".to_string(),
    }];
    assert_eq!(
        VersionCalculator::determine_version_bump(&fix_commits),
        VersionBump::Patch
    );

    // Test no relevant changes
    let chore_commits = vec![ConventionalCommit {
        commit_type: "chore".to_string(),
        scope: None,
        description: "update dependencies".to_string(),
        breaking_change: false,
        message: "chore: update dependencies".to_string(),
        sha: "jkl012".to_string(),
    }];
    assert_eq!(
        VersionCalculator::determine_version_bump(&chore_commits),
        VersionBump::None
    );
}

#[test]
fn test_version_comparison() {
    let v1_0_0 = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: None,
        build: None,
    };

    let v1_0_1 = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 1,
        prerelease: None,
        build: None,
    };

    let v1_1_0 = SemanticVersion {
        major: 1,
        minor: 1,
        patch: 0,
        prerelease: None,
        build: None,
    };

    assert!(v1_0_0 < v1_0_1);
    assert!(v1_0_1 < v1_1_0);
    assert_eq!(v1_0_0, v1_0_0);
}

#[test]
fn test_parse_conventional_commit_basic() {
    let commits = vec![
        (
            "abc123".to_string(),
            "feat: add user authentication".to_string(),
        ),
        ("def456".to_string(), "fix: resolve login bug".to_string()),
        ("ghi789".to_string(), "docs: update README".to_string()),
    ];

    let parsed = VersionCalculator::parse_conventional_commits(&commits);

    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0].commit_type, "feat");
    assert_eq!(parsed[0].description, "add user authentication");
    assert_eq!(parsed[0].breaking_change, false);

    assert_eq!(parsed[1].commit_type, "fix");
    assert_eq!(parsed[1].description, "resolve login bug");
    assert_eq!(parsed[1].breaking_change, false);

    assert_eq!(parsed[2].commit_type, "docs");
    assert_eq!(parsed[2].description, "update README");
    assert_eq!(parsed[2].breaking_change, false);
}

#[test]
fn test_parse_conventional_commit_with_scope() {
    let commits = vec![
        (
            "abc123".to_string(),
            "feat(auth): add OAuth support".to_string(),
        ),
        (
            "def456".to_string(),
            "fix(ui): button alignment issue".to_string(),
        ),
    ];

    let parsed = VersionCalculator::parse_conventional_commits(&commits);

    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].commit_type, "feat");
    assert_eq!(parsed[0].scope, Some("auth".to_string()));
    assert_eq!(parsed[0].description, "add OAuth support");

    assert_eq!(parsed[1].commit_type, "fix");
    assert_eq!(parsed[1].scope, Some("ui".to_string()));
    assert_eq!(parsed[1].description, "button alignment issue");
}

#[test]
fn test_parse_conventional_commit_breaking_change_exclamation() {
    let commits = vec![
        (
            "abc123".to_string(),
            "feat!: remove deprecated API".to_string(),
        ),
        (
            "def456".to_string(),
            "fix(auth)!: change authentication flow".to_string(),
        ),
    ];

    let parsed = VersionCalculator::parse_conventional_commits(&commits);

    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].commit_type, "feat");
    assert_eq!(parsed[0].breaking_change, true);
    assert_eq!(parsed[0].description, "remove deprecated API");

    assert_eq!(parsed[1].commit_type, "fix");
    assert_eq!(parsed[1].scope, Some("auth".to_string()));
    assert_eq!(parsed[1].breaking_change, true);
    assert_eq!(parsed[1].description, "change authentication flow");
}

#[test]
fn test_parse_conventional_commit_breaking_change_footer() {
    let commits = vec![
        (
            "abc123".to_string(),
            "feat: add new feature\n\nBREAKING CHANGE: This removes the old API".to_string(),
        ),
        (
            "def456".to_string(),
            "fix: bug fix\n\nBREAKING-CHANGE: Changes behavior".to_string(),
        ),
    ];

    let parsed = VersionCalculator::parse_conventional_commits(&commits);

    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].commit_type, "feat");
    assert_eq!(parsed[0].breaking_change, true);
    assert_eq!(parsed[0].description, "add new feature");

    assert_eq!(parsed[1].commit_type, "fix");
    assert_eq!(parsed[1].breaking_change, true);
    assert_eq!(parsed[1].description, "bug fix");
}

#[test]
fn test_parse_non_conventional_commit() {
    let commits = vec![
        ("abc123".to_string(), "Update README file".to_string()),
        ("def456".to_string(), "random commit message".to_string()),
        ("ghi789".to_string(), "".to_string()),
    ];

    let parsed = VersionCalculator::parse_conventional_commits(&commits);

    assert_eq!(parsed.len(), 3);
    // Non-conventional commits should be treated as "chore"
    assert_eq!(parsed[0].commit_type, "chore");
    assert_eq!(parsed[0].description, "Update README file");
    assert_eq!(parsed[0].breaking_change, false);

    assert_eq!(parsed[1].commit_type, "chore");
    assert_eq!(parsed[1].description, "random commit message");
    assert_eq!(parsed[1].breaking_change, false);

    assert_eq!(parsed[2].commit_type, "chore");
    assert_eq!(parsed[2].description, "");
    assert_eq!(parsed[2].breaking_change, false);
}

// Enhanced semantic version parsing tests

#[test]
fn test_parse_version_with_prerelease() {
    let version = VersionCalculator::parse_version("1.2.3-alpha.1").unwrap();
    assert_eq!(version.major, 1);
    assert_eq!(version.minor, 2);
    assert_eq!(version.patch, 3);
    assert_eq!(version.prerelease, Some("alpha.1".to_string()));
    assert_eq!(version.build, None);
}

#[test]
fn test_parse_version_with_build_metadata() {
    let version = VersionCalculator::parse_version("1.2.3+20210101.abcd123").unwrap();
    assert_eq!(version.major, 1);
    assert_eq!(version.minor, 2);
    assert_eq!(version.patch, 3);
    assert_eq!(version.prerelease, None);
    assert_eq!(version.build, Some("20210101.abcd123".to_string()));
}

#[test]
fn test_parse_version_with_prerelease_and_build() {
    let version = VersionCalculator::parse_version("1.2.3-beta.2+exp.sha.5114f85").unwrap();
    assert_eq!(version.major, 1);
    assert_eq!(version.minor, 2);
    assert_eq!(version.patch, 3);
    assert_eq!(version.prerelease, Some("beta.2".to_string()));
    assert_eq!(version.build, Some("exp.sha.5114f85".to_string()));
}

#[test]
fn test_parse_version_with_prefix_and_metadata() {
    let version = VersionCalculator::parse_version("v2.0.0-rc.1+build.1").unwrap();
    assert_eq!(version.major, 2);
    assert_eq!(version.minor, 0);
    assert_eq!(version.patch, 0);
    assert_eq!(version.prerelease, Some("rc.1".to_string()));
    assert_eq!(version.build, Some("build.1".to_string()));
}

#[test]
fn test_parse_version_invalid_leading_zeros() {
    assert!(VersionCalculator::parse_version("01.2.3").is_err());
    assert!(VersionCalculator::parse_version("1.02.3").is_err());
    assert!(VersionCalculator::parse_version("1.2.03").is_err());
}

#[test]
fn test_parse_version_invalid_prerelease_leading_zeros() {
    assert!(VersionCalculator::parse_version("1.2.3-01").is_err());
    assert!(VersionCalculator::parse_version("1.2.3-alpha.01").is_err());
}

#[test]
fn test_parse_version_empty_components() {
    assert!(VersionCalculator::parse_version("").is_err());
    assert!(VersionCalculator::parse_version("1..3").is_err());
    assert!(VersionCalculator::parse_version("1.2.").is_err());
    assert!(VersionCalculator::parse_version("1.2.3-").is_err());
    assert!(VersionCalculator::parse_version("1.2.3+").is_err());
}

#[test]
fn test_parse_version_invalid_characters() {
    assert!(VersionCalculator::parse_version("1.2.3-alpha@beta").is_err());
    assert!(VersionCalculator::parse_version("1.2.3+build$123").is_err());
    assert!(VersionCalculator::parse_version("1.2.3-α").is_err()); // Non-ASCII
}

#[test]
fn test_version_formatting_with_prefix() {
    let version = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: Some("alpha.1".to_string()),
        build: Some("build.123".to_string()),
    };

    assert_eq!(
        version.to_string_with_prefix(false),
        "1.2.3-alpha.1+build.123"
    );
    assert_eq!(
        version.to_string_with_prefix(true),
        "v1.2.3-alpha.1+build.123"
    );
}

#[test]
fn test_version_prerelease_detection() {
    let normal = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: None,
        build: None,
    };
    let prerelease = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: Some("alpha.1".to_string()),
        build: None,
    };

    assert!(!normal.is_prerelease());
    assert!(prerelease.is_prerelease());
}

#[test]
fn test_version_build_metadata_detection() {
    let without_build = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: None,
        build: None,
    };
    let with_build = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: None,
        build: Some("build.123".to_string()),
    };

    assert!(!without_build.has_build_metadata());
    assert!(with_build.has_build_metadata());
}

#[test]
fn test_version_precedence_comparison() {
    let v1_0_0 = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: None,
        build: None,
    };
    let v1_0_0_alpha = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: Some("alpha".to_string()),
        build: None,
    };
    let v1_0_0_beta = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: Some("beta".to_string()),
        build: None,
    };
    let v1_0_0_with_build = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: None,
        build: Some("build.123".to_string()),
    };

    use std::cmp::Ordering;

    // Pre-release versions have lower precedence than normal versions
    assert_eq!(v1_0_0_alpha.compare_precedence(&v1_0_0), Ordering::Less);
    assert_eq!(v1_0_0.compare_precedence(&v1_0_0_alpha), Ordering::Greater);

    // Compare pre-release versions alphabetically
    assert_eq!(
        v1_0_0_alpha.compare_precedence(&v1_0_0_beta),
        Ordering::Less
    );

    // Build metadata is ignored in precedence comparison
    assert_eq!(
        v1_0_0.compare_precedence(&v1_0_0_with_build),
        Ordering::Equal
    );
}

#[test]
fn test_complex_prerelease_versions() {
    let version1 = VersionCalculator::parse_version("1.0.0-alpha").unwrap();
    let version2 = VersionCalculator::parse_version("1.0.0-alpha.1").unwrap();
    let version3 = VersionCalculator::parse_version("1.0.0-alpha.beta").unwrap();
    let version4 = VersionCalculator::parse_version("1.0.0-beta").unwrap();
    let version5 = VersionCalculator::parse_version("1.0.0-beta.2").unwrap();
    let version6 = VersionCalculator::parse_version("1.0.0-beta.11").unwrap();
    let version7 = VersionCalculator::parse_version("1.0.0-rc.1").unwrap();
    let version8 = VersionCalculator::parse_version("1.0.0").unwrap();

    // Verify all parsed correctly
    assert!(version1.is_prerelease());
    assert!(version2.is_prerelease());
    assert!(version3.is_prerelease());
    assert!(version4.is_prerelease());
    assert!(version5.is_prerelease());
    assert!(version6.is_prerelease());
    assert!(version7.is_prerelease());
    assert!(!version8.is_prerelease());
}

#[test]
fn test_compare_precedence_numeric_identifiers_compared_as_integers() {
    // semver 2.0 §11.4.1: numeric identifiers are compared as integers, not
    // lexicographically. beta.11 > beta.2 because 11 > 2, but a string comparison
    // would incorrectly return beta.2 as the greater value ("2" > "11" lexically).
    use std::cmp::Ordering;

    let beta_2 = VersionCalculator::parse_version("1.0.0-beta.2").unwrap();
    let beta_11 = VersionCalculator::parse_version("1.0.0-beta.11").unwrap();

    assert_eq!(beta_2.compare_precedence(&beta_11), Ordering::Less);
    assert_eq!(beta_11.compare_precedence(&beta_2), Ordering::Greater);
    assert_eq!(
        beta_11.compare_precedence(&beta_11.clone()),
        Ordering::Equal
    );
}

#[test]
fn test_compare_precedence_semver_spec_full_ordering() {
    // Verifies the complete pre-release ordering example from semver 2.0 spec §11.4:
    // alpha < alpha.1 < alpha.beta < beta < beta.2 < beta.11 < rc.1 < (stable)
    use std::cmp::Ordering;

    let versions = [
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
    ]
    .map(|s| VersionCalculator::parse_version(s).unwrap());

    for window in versions.windows(2) {
        assert_eq!(
            window[0].compare_precedence(&window[1]),
            Ordering::Less,
            "{} should be less than {}",
            window[0],
            window[1]
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// latest_semver_tag
// ─────────────────────────────────────────────────────────────────────────────

fn make_lightweight_tag(name: &str) -> GitTag {
    GitTag {
        name: name.to_string(),
        target_sha: "0000000000000000000000000000000000000000".to_string(),
        tag_type: GitTagType::Lightweight,
        message: None,
        tagger: None,
        created_at: None,
    }
}

#[test]
fn test_latest_semver_tag_with_empty_list_returns_none() {
    assert!(latest_semver_tag(&[], false).is_none());
}

#[test]
fn test_latest_semver_tag_with_all_non_semver_names_returns_none() {
    let tags = vec![
        make_lightweight_tag("latest"),
        make_lightweight_tag("stable"),
        make_lightweight_tag("release-2024"),
        make_lightweight_tag("not-a-version"),
    ];

    assert!(latest_semver_tag(&tags, false).is_none());
}

#[test]
fn test_latest_semver_tag_with_single_valid_tag_returns_it() {
    let tags = vec![make_lightweight_tag("v1.2.3")];

    let result = latest_semver_tag(&tags, false).expect("should return Some");
    assert_eq!(result.major, 1);
    assert_eq!(result.minor, 2);
    assert_eq!(result.patch, 3);
}

#[test]
fn test_latest_semver_tag_returns_highest_of_multiple_tags() {
    let tags = vec![
        make_lightweight_tag("v1.0.0"),
        make_lightweight_tag("v2.1.0"),
        make_lightweight_tag("v1.5.3"),
    ];

    let result = latest_semver_tag(&tags, false).expect("should return Some");
    assert_eq!(result.to_string(), "2.1.0");
}

#[test]
fn test_latest_semver_tag_excludes_prerelease_when_flag_is_false() {
    let tags = vec![
        make_lightweight_tag("v1.0.0-alpha.1"),
        make_lightweight_tag("v0.9.0"),
    ];

    // Pre-release tag is excluded; only v0.9.0 remains
    let result = latest_semver_tag(&tags, false).expect("should return Some");
    assert_eq!(result.to_string(), "0.9.0");
}

#[test]
fn test_latest_semver_tag_includes_prerelease_when_flag_is_true() {
    let tags = vec![
        make_lightweight_tag("v1.0.0-alpha.1"),
        make_lightweight_tag("v0.9.0"),
    ];

    // With include_prerelease = true: v1.0.0-alpha.1 > v0.9.0 by major version
    let result = latest_semver_tag(&tags, true).expect("should return Some");
    assert_eq!(result.to_string(), "1.0.0-alpha.1");
}

#[test]
fn test_latest_semver_tag_with_only_prerelease_and_flag_false_returns_none() {
    let tags = vec![
        make_lightweight_tag("v1.0.0-rc.1"),
        make_lightweight_tag("v2.0.0-beta.3"),
    ];

    // All tags are pre-release; filtering them out leaves nothing
    assert!(latest_semver_tag(&tags, false).is_none());
}

#[test]
fn test_latest_semver_tag_with_only_prerelease_and_flag_true_returns_highest() {
    let tags = vec![
        make_lightweight_tag("v1.0.0-beta.1"),
        make_lightweight_tag("v1.0.0-alpha.2"),
    ];

    // beta comes after alpha lexicographically, so beta.1 > alpha.2
    let result = latest_semver_tag(&tags, true).expect("should return Some");
    assert_eq!(result.to_string(), "1.0.0-beta.1");
}

#[test]
fn test_latest_semver_tag_ignores_non_semver_mixed_with_valid() {
    let tags = vec![
        make_lightweight_tag("myapp-v1"),
        make_lightweight_tag("v1.0.0"),
        make_lightweight_tag("garbage"),
        make_lightweight_tag("v2.0.1"),
        make_lightweight_tag("build-20240101"),
    ];

    let result = latest_semver_tag(&tags, false).expect("should return Some");
    assert_eq!(result.to_string(), "2.0.1");
}

#[test]
fn test_latest_semver_tag_handles_tags_without_v_prefix() {
    // VersionCalculator::parse_version accepts both "1.0.0" and "v1.0.0"
    let tags = vec![make_lightweight_tag("1.0.0"), make_lightweight_tag("2.0.0")];

    let result = latest_semver_tag(&tags, false).expect("should return Some");
    assert_eq!(result.to_string(), "2.0.0");
}

#[test]
fn test_latest_semver_tag_handles_mixed_v_prefix_and_no_prefix() {
    let tags = vec![
        make_lightweight_tag("v1.0.0"),
        make_lightweight_tag("2.0.0"),
    ];

    let result = latest_semver_tag(&tags, false).expect("should return Some");
    assert_eq!(result.to_string(), "2.0.0");
}

#[test]
fn test_latest_semver_tag_stable_beats_same_prerelease_version_when_both_present() {
    // semver: 1.0.0 > 1.0.0-rc.1; stable should win
    let tags = vec![
        make_lightweight_tag("v1.0.0"),
        make_lightweight_tag("v1.0.0-rc.1"),
        make_lightweight_tag("v0.9.0"),
    ];

    let result = latest_semver_tag(&tags, true).expect("should return Some");
    assert_eq!(result.to_string(), "1.0.0");
}

#[test]
fn test_latest_semver_tag_numeric_prerelease_suffix_uses_integer_ordering() {
    // Regression: a lexicographic comparison would return beta.2 as the maximum
    // because "2" > "11" when compared as strings. The correct result is beta.11
    // because semver 2.0 §11.4.1 requires numeric identifiers to be compared as integers.
    let tags = vec![
        make_lightweight_tag("v1.0.0-beta.2"),
        make_lightweight_tag("v1.0.0-beta.11"),
    ];

    let result = latest_semver_tag(&tags, true).expect("should return Some");
    assert_eq!(result.to_string(), "1.0.0-beta.11");
}

// ─────────────────────────────────────────────────────────────────────────────
// resolve_current_version
// ─────────────────────────────────────────────────────────────────────────────

/// Minimal test double for `GitOperations` that serves a fixed list of tags.
struct FakeGitOps {
    tags: Vec<GitTag>,
    fail: bool,
}

impl FakeGitOps {
    fn with_tags(tags: Vec<GitTag>) -> Self {
        Self { tags, fail: false }
    }

    fn always_failing() -> Self {
        Self {
            tags: vec![],
            fail: true,
        }
    }
}

#[async_trait::async_trait]
impl crate::traits::GitOperations for FakeGitOps {
    async fn get_commits_between(
        &self,
        _owner: &str,
        _repo: &str,
        _base: &str,
        _head: &str,
        _options: crate::traits::git_operations::GetCommitsOptions,
    ) -> crate::CoreResult<Vec<crate::traits::git_operations::GitCommit>> {
        unimplemented!()
    }

    async fn get_commit(
        &self,
        _owner: &str,
        _repo: &str,
        _commit_sha: &str,
    ) -> crate::CoreResult<crate::traits::git_operations::GitCommit> {
        unimplemented!()
    }

    async fn list_tags(
        &self,
        _owner: &str,
        _repo: &str,
        _options: crate::traits::git_operations::ListTagsOptions,
    ) -> crate::CoreResult<Vec<GitTag>> {
        if self.fail {
            return Err(crate::CoreError::network("simulated failure"));
        }
        Ok(self.tags.clone())
    }

    async fn get_tag(
        &self,
        _owner: &str,
        _repo: &str,
        _tag_name: &str,
    ) -> crate::CoreResult<crate::traits::git_operations::GitTag> {
        unimplemented!()
    }

    async fn tag_exists(
        &self,
        _owner: &str,
        _repo: &str,
        _tag_name: &str,
    ) -> crate::CoreResult<bool> {
        unimplemented!()
    }

    async fn get_head_commit(
        &self,
        _owner: &str,
        _repo: &str,
        _branch: Option<&str>,
    ) -> crate::CoreResult<crate::traits::git_operations::GitCommit> {
        unimplemented!()
    }

    async fn get_repository_info(
        &self,
        _owner: &str,
        _repo: &str,
    ) -> crate::CoreResult<crate::traits::git_operations::GitRepository> {
        unimplemented!()
    }
}

#[tokio::test]
async fn test_resolve_current_version_with_semver_tags_returns_highest_stable() {
    let ops = FakeGitOps::with_tags(vec![
        make_lightweight_tag("v1.0.0"),
        make_lightweight_tag("v2.3.0"),
        make_lightweight_tag("v2.3.0-rc.1"),
        make_lightweight_tag("not-semver"),
    ]);

    let result = resolve_current_version(&ops, "owner", "repo", false)
        .await
        .expect("should not fail");

    assert_eq!(result.expect("should be Some").to_string(), "2.3.0");
}

#[tokio::test]
async fn test_resolve_current_version_with_no_tags_returns_none() {
    let ops = FakeGitOps::with_tags(vec![]);

    let result = resolve_current_version(&ops, "owner", "repo", false)
        .await
        .expect("should not fail");

    assert!(result.is_none());
}

#[tokio::test]
async fn test_resolve_current_version_includes_prerelease_when_opted_in() {
    let ops = FakeGitOps::with_tags(vec![
        make_lightweight_tag("v1.0.0-alpha.1"),
        make_lightweight_tag("v0.9.0"),
    ]);

    // v1.0.0-alpha.1 wins because major 1 > major 0
    let result = resolve_current_version(&ops, "owner", "repo", true)
        .await
        .expect("should not fail");

    assert_eq!(result.expect("should be Some").to_string(), "1.0.0-alpha.1");
}

#[tokio::test]
async fn test_resolve_current_version_propagates_api_errors() {
    let ops = FakeGitOps::always_failing();

    let result = resolve_current_version(&ops, "owner", "repo", false).await;

    assert!(result.is_err());
}

// ─────────────────────────────────────────────────────────────────────────────
// apply_bump_floor — additional unit tests (spec §9)
// ─────────────────────────────────────────────────────────────────────────────

/// Spec §9 row: "Floor with pre-release current version"
/// current=2.0.0-rc.1, calculated=2.0.0, floor=Major → 3.0.0
///
/// `next_major()` on a pre-release version strips the pre-release tag and
/// bumps the major component, so 2.0.0-rc.1 → 3.0.0.  The calculated version
/// (2.0.0) is less than the floor (3.0.0), so the floor wins.
#[test]
fn test_apply_bump_floor_with_prerelease_current_version() {
    let current = SemanticVersion {
        major: 2,
        minor: 0,
        patch: 0,
        prerelease: Some("rc.1".to_string()),
        build: None,
    };
    let calculated = SemanticVersion {
        major: 2,
        minor: 0,
        patch: 0,
        prerelease: None,
        build: None,
    };

    let result = apply_bump_floor(&current, &calculated, &BumpKind::Major);

    assert_eq!(result.to_string(), "3.0.0");
}

/// Spec §9 row: "Floor raises patch → minor"
/// current=1.2.3, calculated=1.2.4 (patch bump), floor=Minor → 1.3.0
///
/// The floor version from `next_minor()` is 1.3.0, which exceeds the
/// calculated patch bump 1.2.4, so the floor is applied.
#[test]
fn test_apply_bump_floor_raises_patch_to_minor() {
    let current = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: None,
        build: None,
    };
    let calculated = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 4,
        prerelease: None,
        build: None,
    };

    let result = apply_bump_floor(&current, &calculated, &BumpKind::Minor);

    assert_eq!(result.to_string(), "1.3.0");
}

// ─────────────────────────────────────────────────────────────────────────────
// apply_semver_bump — canonical free function
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn apply_semver_bump_major_bumps_major_for_v1_plus() {
    let base = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: None,
        build: None,
    };
    let result = apply_semver_bump(&base, VersionBump::Major);
    assert_eq!(result.major, 2);
    assert_eq!(result.minor, 0);
    assert_eq!(result.patch, 0);
    assert!(result.prerelease.is_none());
    assert!(result.build.is_none());
}

#[test]
fn apply_semver_bump_major_on_pre_one_zero_bumps_minor_not_major() {
    // The canonical pre-1.0 rule: breaking change on 0.x must not cross the major boundary.
    let base = SemanticVersion {
        major: 0,
        minor: 1,
        patch: 0,
        prerelease: None,
        build: None,
    };
    let result = apply_semver_bump(&base, VersionBump::Major);
    assert_eq!(result.major, 0, "major must stay 0 in pre-1.0 mode");
    assert_eq!(result.minor, 2, "0.1.0 + Major → 0.2.0, not 1.0.0");
    assert_eq!(result.patch, 0);
}

#[test]
fn apply_semver_bump_minor_increments_minor_and_resets_patch() {
    let base = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: None,
        build: None,
    };
    let result = apply_semver_bump(&base, VersionBump::Minor);
    assert_eq!(result.major, 1);
    assert_eq!(result.minor, 3);
    assert_eq!(result.patch, 0);
}

#[test]
fn apply_semver_bump_patch_increments_patch_only() {
    let base = SemanticVersion {
        major: 1,
        minor: 2,
        patch: 3,
        prerelease: None,
        build: None,
    };
    let result = apply_semver_bump(&base, VersionBump::Patch);
    assert_eq!(result.major, 1);
    assert_eq!(result.minor, 2);
    assert_eq!(result.patch, 4);
}

#[test]
fn apply_semver_bump_none_leaves_version_unchanged() {
    let base = SemanticVersion {
        major: 3,
        minor: 4,
        patch: 5,
        prerelease: None,
        build: None,
    };
    let result = apply_semver_bump(&base, VersionBump::None);
    assert_eq!(result, base);
}

#[test]
fn apply_semver_bump_strips_prerelease_and_build_metadata() {
    // The output of a bump should never carry pre-release/build from the input.
    let base = SemanticVersion {
        major: 1,
        minor: 0,
        patch: 0,
        prerelease: Some("rc.1".to_string()),
        build: Some("20240101".to_string()),
    };
    let result = apply_semver_bump(&base, VersionBump::Patch);
    assert!(
        result.prerelease.is_none(),
        "bumped version must not carry pre-release tag"
    );
    assert!(
        result.build.is_none(),
        "bumped version must not carry build metadata"
    );
    assert_eq!(result.to_string(), "1.0.1");
}

// Cross-entry-point consistency test: all three calculator paths must produce
// identical output for the same (0.1.0, Major) input, exercising the pre-1.0 rule.
#[cfg(test)]
mod cross_calculator_consistency {
    use super::*;
    use crate::default_version_calculator::DefaultVersionCalculator;
    use crate::github_version_calculator::GitHubVersionCalculator;
    use crate::traits::git_operations::{
        GetCommitsOptions, GitCommit, GitOperations, GitRepository, ListTagsOptions,
    };
    use crate::traits::github_operations::{
        CollaboratorPermission, CreatePullRequestParams, CreateReleaseParams, GitHubOperations,
        GitUser, Label, PullRequest, Release, Repository, Tag, UpdateReleaseParams,
    };
    use crate::traits::version_calculator::{
        VersionBump, VersionCalculator as VersionCalculatorTrait,
    };
    use async_trait::async_trait;

    // Minimal stub that satisfies GitHubOperations for GitHubVersionCalculator.
    #[derive(Clone)]
    struct StubGitHub;

    #[async_trait]
    impl GitOperations for StubGitHub {
        async fn get_commits_between(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: GetCommitsOptions,
        ) -> crate::CoreResult<Vec<GitCommit>> {
            Ok(vec![])
        }
        async fn get_commit(&self, _: &str, _: &str, _: &str) -> crate::CoreResult<GitCommit> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn list_tags(
            &self,
            _: &str,
            _: &str,
            _: ListTagsOptions,
        ) -> crate::CoreResult<Vec<GitTag>> {
            Ok(vec![])
        }
        async fn get_tag(&self, _: &str, _: &str, _: &str) -> crate::CoreResult<GitTag> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn tag_exists(&self, _: &str, _: &str, _: &str) -> crate::CoreResult<bool> {
            Ok(false)
        }
        async fn get_head_commit(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
        ) -> crate::CoreResult<GitCommit> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn get_repository_info(&self, _: &str, _: &str) -> crate::CoreResult<GitRepository> {
            Err(crate::CoreError::not_found("stub"))
        }
    }

    #[async_trait]
    impl GitHubOperations for StubGitHub {
        async fn add_labels(&self, _: &str, _: &str, _: u64, _: &[&str]) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn create_branch(&self, _: &str, _: &str, _: &str, _: &str) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn create_issue_comment(
            &self,
            _: &str,
            _: &str,
            _: u64,
            _: &str,
        ) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn create_pull_request(
            &self,
            _: &str,
            _: &str,
            _: CreatePullRequestParams,
        ) -> crate::CoreResult<PullRequest> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn create_release(
            &self,
            _: &str,
            _: &str,
            _: CreateReleaseParams,
        ) -> crate::CoreResult<Release> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn create_tag(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: Option<String>,
            _: Option<GitUser>,
        ) -> crate::CoreResult<Tag> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn delete_branch(&self, _: &str, _: &str, _: &str) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn force_update_branch(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
        ) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn get_collaborator_permission(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> crate::CoreResult<CollaboratorPermission> {
            Ok(CollaboratorPermission::Write)
        }
        async fn create_issue(
            &self,
            _: &str,
            _: &str,
            _: crate::traits::github_operations::CreateIssueParams,
        ) -> crate::CoreResult<crate::traits::github_operations::Issue> {
            Err(CoreError::not_supported("create_issue", "stub"))
        }
        async fn list_issues(
            &self,
            _: &str,
            _: &str,
            _: crate::traits::github_operations::ListIssuesOptions,
        ) -> crate::CoreResult<Vec<crate::traits::github_operations::Issue>> {
            Ok(vec![])
        }
        async fn get_app_bot_login(&self) -> crate::CoreResult<String> {
            Ok("release-regent[bot]".to_string())
        }

        async fn get_installation_id_for_repo(&self, _: &str, _: &str) -> crate::CoreResult<u64> {
            Ok(0)
        }
        async fn get_latest_release(&self, _: &str, _: &str) -> crate::CoreResult<Option<Release>> {
            Ok(None)
        }
        async fn get_pull_request(
            &self,
            _: &str,
            _: &str,
            _: u64,
        ) -> crate::CoreResult<PullRequest> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn get_release_by_tag(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> crate::CoreResult<Release> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn list_pr_labels(&self, _: &str, _: &str, _: u64) -> crate::CoreResult<Vec<Label>> {
            Ok(vec![])
        }
        async fn list_pull_requests_for_commit(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> crate::CoreResult<Vec<PullRequest>> {
            Ok(vec![])
        }
        async fn list_pull_requests(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
            _: Option<&str>,
            _: Option<u8>,
            _: Option<u32>,
        ) -> crate::CoreResult<Vec<PullRequest>> {
            Ok(vec![])
        }
        async fn list_releases(
            &self,
            _: &str,
            _: &str,
            _: Option<u8>,
            _: Option<u32>,
        ) -> crate::CoreResult<Vec<Release>> {
            Ok(vec![])
        }
        async fn remove_label(&self, _: &str, _: &str, _: u64, _: &str) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn search_pull_requests(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> crate::CoreResult<Vec<PullRequest>> {
            Ok(vec![])
        }
        async fn update_pull_request(
            &self,
            _: &str,
            _: &str,
            _: u64,
            _: Option<String>,
            _: Option<String>,
            _: Option<String>,
        ) -> crate::CoreResult<PullRequest> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn update_release(
            &self,
            _: &str,
            _: &str,
            _: u64,
            _: UpdateReleaseParams,
        ) -> crate::CoreResult<Release> {
            Err(crate::CoreError::not_found("stub"))
        }
        async fn upsert_file(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
        ) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn get_file_content(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
        ) -> crate::CoreResult<Option<String>> {
            Ok(None)
        }
        async fn batch_commit_files(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &[crate::traits::github_operations::FileUpdate],
            _: &str,
        ) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn batch_commit_files_rebased(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &[crate::traits::github_operations::FileUpdate],
            _: &str,
            _: &str,
        ) -> crate::CoreResult<()> {
            Ok(())
        }
        async fn list_issue_comments(
            &self,
            _: &str,
            _: &str,
            _: u64,
        ) -> crate::CoreResult<Vec<crate::traits::github_operations::IssueComment>> {
            Ok(vec![])
        }
        async fn update_issue_comment(
            &self,
            _: &str,
            _: &str,
            _: u64,
            _: &str,
        ) -> crate::CoreResult<()> {
            Ok(())
        }
        fn scoped_to(&self, _: u64) -> Self {
            Self
        }
    }

    #[test]
    fn all_three_calculators_agree_on_pre_one_zero_major_bump() {
        // ( 0.1.0, Major ) → 0.2.0 — the pre-1.0 rule — must be identical
        // across all three calculator paths.
        let base = SemanticVersion {
            major: 0,
            minor: 1,
            patch: 0,
            prerelease: None,
            build: None,
        };

        // Path 1: VersionCalculator (core versioning engine)
        let v1 = VersionCalculator::apply_version_bump(&base, &VersionBump::Major);
        assert_eq!(v1.to_string(), "0.2.0", "VersionCalculator path");

        // Path 2: DefaultVersionCalculator
        let calc2 = DefaultVersionCalculator::new();
        let v2 = calc2
            .apply_version_bump(base.clone(), VersionBump::Major, None, None)
            .expect("DefaultVersionCalculator::apply_version_bump should not fail");
        assert_eq!(v2.to_string(), "0.2.0", "DefaultVersionCalculator path");

        // Path 3: GitHubVersionCalculator (via apply_version_bump trait method)
        let calc3 = GitHubVersionCalculator::new(StubGitHub);
        let v3 = calc3
            .apply_version_bump(base.clone(), VersionBump::Major, None, None)
            .expect("GitHubVersionCalculator::apply_version_bump should not fail");
        assert_eq!(v3.to_string(), "0.2.0", "GitHubVersionCalculator path");

        assert_eq!(
            v1, v2,
            "VersionCalculator and DefaultVersionCalculator must agree"
        );
        assert_eq!(
            v2, v3,
            "DefaultVersionCalculator and GitHubVersionCalculator must agree"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Property-based tests
//
// These tests verify structural invariants of `latest_semver_tag` that unit
// tests alone cannot exhaustively cover — in particular, that the maximum is
// always correctly chosen across arbitrary mixes of valid and invalid tag names.
// ─────────────────────────────────────────────────────────────────────────────

mod property_tests {
    use super::*;
    use proptest::prelude::*;
    use std::cmp::Ordering;

    /// Generates a tag name that is either a valid semver string (stable or
    /// prerelease) or a non-semver label, representing the typical mix of tags
    /// found in real repositories.
    fn semver_or_label_strategy() -> impl Strategy<Value = String> {
        prop_oneof![
            // Valid stable semver with "v" prefix.
            (0u64..50u64, 0u64..50u64, 0u64..50u64)
                .prop_map(|(ma, mi, pa)| format!("v{ma}.{mi}.{pa}")),
            // Valid stable semver without "v" prefix.
            (0u64..50u64, 0u64..50u64, 0u64..50u64)
                .prop_map(|(ma, mi, pa)| format!("{ma}.{mi}.{pa}")),
            // Valid prerelease semver (rc style).
            (0u64..10u64, 0u64..10u64, 0u64..10u64, 1u64..5u64)
                .prop_map(|(ma, mi, pa, rc)| format!("v{ma}.{mi}.{pa}-rc.{rc}")),
            // Non-semver labels that `VersionCalculator::parse_version` rejects.
            prop_oneof![
                Just("latest".to_string()),
                Just("stable".to_string()),
                Just("release-2024".to_string()),
                Just("not-a-version".to_string()),
                Just("HEAD".to_string()),
            ],
        ]
    }

    proptest! {
        /// The result of `latest_semver_tag` is always `None` when no input tag
        /// name parses as a valid semver, and always `Some(max)` otherwise, where
        /// `max` is the version with the highest semver precedence in the input.
        #[test]
        fn prop_latest_semver_tag_result_is_none_or_maximum(
            names in prop::collection::vec(semver_or_label_strategy(), 0..15)
        ) {
            let tags: Vec<GitTag> = names
                .iter()
                .map(|n| make_lightweight_tag(n))
                .collect();
            let result = latest_semver_tag(&tags, true);

            let parseable: Vec<SemanticVersion> = names
                .iter()
                .filter_map(|n| VersionCalculator::parse_version(n).ok())
                .collect();

            if parseable.is_empty() {
                prop_assert!(
                    result.is_none(),
                    "expected None when no tags parse as semver"
                );
            } else {
                let found = result.expect("expected Some when parseable versions exist");
                // Every parseable version in the input must have precedence ≤ the result.
                for v in &parseable {
                    prop_assert!(
                        v.compare_precedence(&found) != Ordering::Greater,
                        "parseable version {v} has higher precedence than the returned {found}"
                    );
                }
            }
        }

        /// When `include_prerelease = false`, the returned version is never a
        /// prerelease, regardless of what tags are in the input.
        #[test]
        fn prop_latest_semver_tag_result_not_prerelease_when_flag_false(
            names in prop::collection::vec(semver_or_label_strategy(), 0..15)
        ) {
            let tags: Vec<GitTag> = names
                .iter()
                .map(|n| make_lightweight_tag(n))
                .collect();

            if let Some(v) = latest_semver_tag(&tags, false) {
                prop_assert!(
                    !v.is_prerelease(),
                    "result {v} is prerelease but include_prerelease = false"
                );
            }
        }

        /// Semver 2.0 spec: a stable version always has higher precedence than a
        /// prerelease with the same `major.minor.patch` core.  The function must
        /// therefore return the stable version when both are present in the input.
        #[test]
        fn prop_latest_semver_tag_stable_beats_prerelease_with_same_core(
            major in 0u64..20u64,
            minor in 0u64..20u64,
            patch in 0u64..20u64,
            rc    in 1u64..5u64,
        ) {
            let stable_name    = format!("v{major}.{minor}.{patch}");
            let prerelease_name = format!("v{major}.{minor}.{patch}-rc.{rc}");
            let tags = vec![
                make_lightweight_tag(&stable_name),
                make_lightweight_tag(&prerelease_name),
            ];
            let result = latest_semver_tag(&tags, true).expect("should be Some");
            prop_assert!(
                !result.is_prerelease(),
                "stable {stable_name} should beat prerelease {prerelease_name}; got {result}"
            );
        }

        /// The returned version must always be derivable from one of the input tag
        /// names — `latest_semver_tag` never fabricates versions out of thin air.
        #[test]
        fn prop_latest_semver_tag_result_is_derived_from_input(
            names in prop::collection::vec(semver_or_label_strategy(), 1..15)
        ) {
            let tags: Vec<GitTag> = names
                .iter()
                .map(|n| make_lightweight_tag(n))
                .collect();

            if let Some(result) = latest_semver_tag(&tags, true) {
                let parseable: Vec<SemanticVersion> = names
                    .iter()
                    .filter_map(|n| VersionCalculator::parse_version(n).ok())
                    .collect();
                prop_assert!(
                    parseable.iter().any(|v| v == &result),
                    "result {result} does not correspond to any parsed input version"
                );
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// BumpKind ordering and `highest_bump_kind` (task #211, scenarios 2/3/4)
//
// `BumpKind` must support `Major > Minor > Patch` so that the highest
// outstanding `rr:override-*` label across several PRs can be computed. The
// naive `#[derive(PartialOrd, Ord)]` would order variants by *declaration*
// order (Major < Minor < Patch) — the exact opposite of the required business
// ordering — so these tests fail against that naive derive and only pass
// against a deliberate `Ord` implementation.
//
// `highest_bump_kind` is a free function assumed to live in
// `release_regent_core::versioning` with the signature:
//
// ```rust,ignore
// pub fn highest_bump_kind<I: IntoIterator<Item = BumpKind>>(kinds: I) -> Option<BumpKind>;
// ```
// ─────────────────────────────────────────────────────────────────────────────

mod bump_kind_ordering_tests {
    use super::*;
    use std::cmp::Ordering;

    // ── Tier 1: specification tests ─────────────────────────────────────────

    #[test]
    fn test_bump_kind_major_outranks_minor() {
        assert!(BumpKind::Major > BumpKind::Minor);
    }

    #[test]
    fn test_bump_kind_minor_outranks_patch() {
        assert!(BumpKind::Minor > BumpKind::Patch);
    }

    #[test]
    fn test_bump_kind_major_outranks_patch() {
        // Transitivity: a naive partial ordering that only compares adjacent
        // variants correctly could still get the non-adjacent pair wrong.
        assert!(BumpKind::Major > BumpKind::Patch);
    }

    #[test]
    fn test_bump_kind_equal_kind_is_equal() {
        assert_eq!(BumpKind::Minor.cmp(&BumpKind::Minor), Ordering::Equal);
    }

    #[test]
    fn test_highest_bump_kind_returns_major_when_present_with_others() {
        let kinds = vec![BumpKind::Minor, BumpKind::Major, BumpKind::Patch];
        assert_eq!(highest_bump_kind(kinds), Some(BumpKind::Major));
    }

    #[test]
    fn test_highest_bump_kind_returns_minor_when_major_absent() {
        let kinds = vec![BumpKind::Patch, BumpKind::Minor];
        assert_eq!(highest_bump_kind(kinds), Some(BumpKind::Minor));
    }

    #[test]
    fn test_highest_bump_kind_returns_none_for_empty_iterator() {
        let kinds: Vec<BumpKind> = vec![];
        assert_eq!(highest_bump_kind(kinds), None);
    }

    // ── Tier 2: boundary / adversarial tests ────────────────────────────────

    /// N=1 boundary: a stub that always returns `None` (ignoring the input)
    /// fails this test, since a single-element iterator must yield that
    /// element back.
    #[test]
    fn test_highest_bump_kind_single_element_returns_itself() {
        assert_eq!(
            highest_bump_kind(vec![BumpKind::Patch]),
            Some(BumpKind::Patch)
        );
    }

    /// Duplicate highest-ranked entries must not panic or produce a spurious
    /// result — the tie resolves to that same kind.
    #[test]
    fn test_highest_bump_kind_ties_resolve_to_that_kind() {
        let kinds = vec![BumpKind::Major, BumpKind::Major, BumpKind::Minor];
        assert_eq!(highest_bump_kind(kinds), Some(BumpKind::Major));
    }

    /// Order independence: a stub that just returns `kinds.into_iter().next()`
    /// (first element) passes when Major happens to be first, but fails here
    /// because Major is listed last.
    #[test]
    fn test_highest_bump_kind_is_independent_of_input_order() {
        let forward = vec![BumpKind::Patch, BumpKind::Minor, BumpKind::Major];
        let reversed = vec![BumpKind::Major, BumpKind::Minor, BumpKind::Patch];
        assert_eq!(highest_bump_kind(forward), Some(BumpKind::Major));
        assert_eq!(highest_bump_kind(reversed), Some(BumpKind::Major));
    }

    /// A stub `Ord` impl that returns `Ordering::Equal` for every comparison
    /// would leave a deliberately-shuffled vector unsorted by `sort()`. This
    /// test fails against such a stub because the sorted result would not
    /// match the expected ascending severity order.
    #[test]
    fn test_bump_kind_ordering_is_total_via_sort() {
        let mut kinds = vec![BumpKind::Minor, BumpKind::Patch, BumpKind::Major];
        kinds.sort();
        assert_eq!(
            kinds,
            vec![BumpKind::Patch, BumpKind::Minor, BumpKind::Major],
            "ascending sort must order Patch < Minor < Major"
        );
    }

    // ── Tier 3: property-based tests ────────────────────────────────────────

    mod property_tests {
        use super::*;
        use proptest::prelude::*;

        fn bump_kind_strategy() -> impl Strategy<Value = BumpKind> {
            prop_oneof![
                Just(BumpKind::Major),
                Just(BumpKind::Minor),
                Just(BumpKind::Patch),
            ]
        }

        proptest! {
            /// `highest_bump_kind` returns `None` iff the input is empty, and
            /// otherwise returns a kind that is `>=` every element supplied.
            #[test]
            fn prop_highest_bump_kind_is_none_or_maximum(
                kinds in prop::collection::vec(bump_kind_strategy(), 0..10)
            ) {
                let result = highest_bump_kind(kinds.clone());

                if kinds.is_empty() {
                    prop_assert!(result.is_none(), "expected None for empty input");
                } else {
                    let found = result.expect("expected Some for non-empty input");
                    for k in &kinds {
                        prop_assert!(
                            k <= &found,
                            "element {k:?} outranks the returned maximum {found:?}"
                        );
                    }
                    // The maximum must itself have been present in the input.
                    prop_assert!(
                        kinds.iter().any(|k| *k == found),
                        "returned maximum {found:?} was not present in the input"
                    );
                }
            }

            /// The result is invariant under permutation of the input — in
            /// particular, reversing the input never changes the answer.
            #[test]
            fn prop_highest_bump_kind_is_order_independent(
                kinds in prop::collection::vec(bump_kind_strategy(), 1..10)
            ) {
                let forward = highest_bump_kind(kinds.clone());
                let mut reversed_input = kinds.clone();
                reversed_input.reverse();
                let reversed = highest_bump_kind(reversed_input);
                prop_assert_eq!(forward, reversed);
            }

            /// If any element in the input is `Major`, the result must be
            /// `Major` — the highest severity always wins regardless of how
            /// many lower-severity entries surround it.
            #[test]
            fn prop_highest_bump_kind_major_always_wins_when_present(
                kinds in prop::collection::vec(bump_kind_strategy(), 1..10)
            ) {
                let has_major = kinds.iter().any(|k| *k == BumpKind::Major);
                let result = highest_bump_kind(kinds);
                if has_major {
                    prop_assert_eq!(result, Some(BumpKind::Major));
                }
            }
        }
    }
}
