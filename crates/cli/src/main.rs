//! Command-line interface for Release Regent
//!
//! This application provides local testing and configuration tools for Release Regent.

use clap::{Args, Parser, Subcommand};
use release_regent_core::{
    traits::event_source::{EventSourceKind, EventType, ProcessingEvent, RepositoryInfo},
    MergedPullRequestHandler,
};
use std::path::PathBuf;
use tracing::{debug, info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

mod errors;
mod factory;
mod version_calculator;

use errors::{CliError, CliResult};
use factory::{create_mock_processor, create_production_processor};

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;

/// Release Regent CLI
#[derive(Parser, Debug)]
#[command(name = "rr")]
#[command(about = "Release Regent - Automated GitHub release management")]
#[command(long_about = r#"
Release Regent is a GitHub App that automates release management by creating
and updating release pull requests, calculating semantic versions, and
publishing GitHub releases.

This CLI provides tools for local testing and configuration management.
"#)]
#[command(version)]
struct Cli {
    /// Enable verbose logging
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Configuration file path
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Generate sample configuration files
    Init(InitArgs),
    /// Process webhook events locally
    Run(RunArgs),
    /// Test parsing and changelog generation from Git history
    Test(TestArgs),
    /// Generate test data files for development workflows
    Generate(GenerateArgs),
}

#[derive(Args, Debug)]
struct InitArgs {
    /// Output directory for generated files
    #[arg(short, long, default_value = ".")]
    output_dir: PathBuf,

    /// Configuration template type
    #[arg(short, long, default_value = "basic")]
    template: String,

    /// Overwrite existing files
    #[arg(long)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct RunArgs {
    /// Webhook event file (JSON format)
    #[arg(short, long)]
    event_file: PathBuf,

    /// Internal Release Regent event type. Valid values: `pull_request_merged`,
    /// `release_pr_merged`, `pull_request_comment_received`, `pull_request_opened`,
    /// `pull_request_updated`.  GitHub native event names (e.g. `pull_request`,
    /// `push`) are NOT accepted here — use the mapping documented in the README.
    /// Tip: inspect `action` in the JSON payload to determine the correct value.
    #[arg(long, default_value = "pull_request_merged")]
    event_type: String,

    /// Dry run mode (no actual operations)
    #[arg(short, long)]
    dry_run: bool,

    /// Use mock dependencies instead of real GitHub API credentials
    #[arg(long)]
    mock: bool,

    /// Configuration file path
    #[arg(short, long)]
    config_path: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct TestArgs {
    /// Number of commits to analyse from current HEAD
    #[arg(short = 'n', long, default_value = "10")]
    commits: usize,

    /// Starting commit SHA (defaults to HEAD)
    #[arg(short, long)]
    from: Option<String>,

    /// Show detailed commit parsing
    #[arg(short, long)]
    verbose: bool,

    /// Current version to calculate next version from
    #[arg(long)]
    current_version: Option<String>,
}

#[derive(Args, Debug)]
struct GenerateArgs {
    /// Output directory for generated files
    #[arg(short, long, default_value = ".")]
    output_dir: PathBuf,

    /// Type of test data to generate: webhook, config, or all
    #[arg(short, long, default_value = "all")]
    kind: String,

    /// Overwrite existing files
    #[arg(long)]
    overwrite: bool,
}

/// Execute the init command
async fn execute_init(args: InitArgs) -> CliResult<()> {
    info!("Initializing Release Regent configuration");
    debug!("Init args: {:?}", args);

    // Create output directory if it doesn't exist
    if !args.output_dir.exists() {
        tokio::fs::create_dir_all(&args.output_dir).await?;
        info!("Created output directory: {}", args.output_dir.display());
    }

    // Generate sample configuration
    let config_path = args.output_dir.join(".release-regent.toml");

    if config_path.exists() && !args.overwrite {
        return Err(CliError::config_file(
            "Configuration file already exists. Use --overwrite to replace it.",
        ));
    }

    let default_config = release_regent_core::config::ReleaseRegentConfig::default();
    let config_toml = toml::to_string_pretty(&default_config)?;

    tokio::fs::write(&config_path, config_toml).await?;
    info!("Generated configuration file: {}", config_path.display());

    // Generate sample webhook payload
    let webhook_path = args.output_dir.join("sample-webhook.json");
    let sample_webhook = generate_sample_webhook();

    tokio::fs::write(&webhook_path, sample_webhook).await?;
    info!("Generated sample webhook file: {}", webhook_path.display());

    println!("✅ Release Regent configuration initialized successfully!");
    println!("📝 Configuration file: {}", config_path.display());
    println!("🔗 Sample webhook: {}", webhook_path.display());
    println!();
    println!("Next steps:");
    println!(
        "1. Edit {} to customize your configuration",
        config_path.display()
    );
    println!(
        "2. Test with: rr run --event-file {}",
        webhook_path.display()
    );

    Ok(())
}

/// Execute the run command, routing to mock or production processor via `--mock`.
async fn execute_run(args: RunArgs) -> CliResult<()> {
    info!("Processing webhook event locally");
    debug!("Run args: {:?}", args);

    if args.dry_run {
        info!("Running in dry-run mode — no actual operations will be performed");
    }

    // Validate that an explicit config file, when provided, actually exists.
    if let Some(ref config_path) = args.config_path {
        if !config_path.exists() {
            return Err(CliError::config_file(format!(
                "Configuration file not found: {}. Run 'rr init' to create one.",
                config_path.display()
            )));
        }
    }

    // Load and parse the webhook JSON file.
    if !args.event_file.exists() {
        return Err(CliError::invalid_argument(
            "--event-file",
            format!("File not found: {}", args.event_file.display()),
        ));
    }

    let event_json = tokio::fs::read_to_string(&args.event_file).await?;
    info!("Loaded webhook event from: {}", args.event_file.display());

    let payload: serde_json::Value = serde_json::from_str(&event_json)
        .map_err(|e| CliError::invalid_argument("--event-file", format!("Invalid JSON: {e}")))?;

    let event_type = args.event_type.clone();

    info!(
        "Parsed webhook event: type={}, dry_run={}, mock={}",
        event_type, args.dry_run, args.mock
    );

    if args.dry_run {
        info!("Dry-run mode: no operations performed");
        println!("Dry run completed - no changes made");
        return Ok(());
    }

    if args.mock {
        info!("Mock mode: using in-process mocks (no GitHub credentials required)");
        let processor = create_mock_processor();
        dispatch_event(processor, &event_type, payload).await?;
        return Ok(());
    }

    // Production mode: requires GitHub App credentials in environment
    let processor = create_production_processor().await?;
    dispatch_event(processor, &event_type, payload).await?;
    Ok(())
}

/// Construct a [`ProcessingEvent`] from parsed webhook JSON and dispatch it to
/// the appropriate handler method on `processor`.
///
/// # Event type format
///
/// `raw_event_type` must be one of Release Regent's **internal** event type
/// strings, **not** the GitHub `X-GitHub-Event` header value:
///
/// | Internal string                   | Triggered by                                     |
/// |-----------------------------------|--------------------------------------------------|
/// | `pull_request_merged`             | PR merged into a non-release branch              |
/// | `release_pr_merged`               | Release PR (branch `release/vX.Y.Z`) merged     |
/// | `pull_request_comment_received`   | Comment posted on any PR                         |
/// | `pull_request_opened`             | PR opened (action `opened`)                      |
/// | `pull_request_updated`            | PR updated (action `edited` / `synchronize`)     |
///
/// Any other string routes to the `Unknown` arm and is silently dropped.
///
/// # Repository and installation metadata
///
/// Repository metadata (`owner`, `name`, `default_branch`) is extracted from the
/// standard GitHub `repository` object embedded in the webhook payload.
/// The `installation.id` field is extracted when present; missing installation
/// context defaults to `0`.  A warning is emitted when `installation_id == 0`
/// and the processor is in production mode, because GitHub App authentication
/// requires a non-zero installation ID.
async fn dispatch_event<H: MergedPullRequestHandler>(
    processor: H,
    raw_event_type: &str,
    payload: serde_json::Value,
) -> CliResult<()> {
    // Extract repository info from the GitHub-standard `repository` object.
    let owner = payload["repository"]["owner"]["login"]
        .as_str()
        .unwrap_or("unknown")
        .to_string();
    let repo_name = payload["repository"]["name"]
        .as_str()
        .unwrap_or("unknown")
        .to_string();
    let default_branch = payload["repository"]["default_branch"]
        .as_str()
        .unwrap_or("main")
        .to_string();

    if owner == "unknown" || repo_name == "unknown" {
        warn!(
            "Could not extract owner/repo from webhook payload — \
             ensure the file contains a GitHub-format 'repository' object"
        );
    }

    let installation_id = payload["installation"]["id"].as_u64().unwrap_or(0);
    if installation_id == 0 {
        // Non-zero installation ID is required for GitHub App authentication.
        // In mock mode this is harmless; in production it will cause an auth
        // failure when attempting to acquire an installation access token.
        warn!(
            "installation_id is 0: the webhook payload is missing \
             'installation.id'. In production mode this will cause a \
             GitHub App authentication error. Add an \"installation\" object \
             to the webhook JSON or use --mock."
        );
    }

    let event = ProcessingEvent {
        event_id: uuid::Uuid::new_v4().to_string(),
        correlation_id: uuid::Uuid::new_v4().to_string(),
        event_type: EventType::from(raw_event_type),
        repository: RepositoryInfo {
            owner: owner.clone(),
            name: repo_name.clone(),
            default_branch,
        },
        payload,
        received_at: chrono::Utc::now(),
        source: EventSourceKind::Webhook,
        installation_id,
    };

    info!(
        owner = %owner,
        repo = %repo_name,
        event_type = %event.event_type,
        installation_id,
        "Dispatching event to processor"
    );

    match &event.event_type {
        EventType::PullRequestMerged => {
            processor
                .handle_merged_pull_request(&event)
                .await
                .map_err(CliError::from)?;
        }
        EventType::ReleasePrMerged => {
            processor
                .handle_release_pr_merged(&event)
                .await
                .map_err(CliError::from)?;
        }
        EventType::PullRequestCommentReceived => {
            processor
                .handle_pr_comment(&event)
                .await
                .map_err(CliError::from)?;
        }
        EventType::PullRequestOpened | EventType::PullRequestUpdated => {
            processor
                .handle_pull_request_activity(&event)
                .await
                .map_err(CliError::from)?;
        }
        EventType::Unknown(raw) => {
            warn!(event_type = %raw, "Unrecognised event type — dropping");
        }
    }

    println!("✅ Event processed successfully");
    Ok(())
}

/// Execute the generate command — write test data files to the output directory.
async fn execute_generate(args: GenerateArgs) -> CliResult<()> {
    info!("Generating test data files");
    debug!("Generate args: {:?}", args);

    tokio::fs::create_dir_all(&args.output_dir).await?;

    let wants_webhook = args.kind == "webhook" || args.kind == "all";
    let wants_config = args.kind == "config" || args.kind == "all";

    if wants_webhook {
        let path = args.output_dir.join("sample-webhook.json");
        if path.exists() && !args.overwrite {
            return Err(CliError::config_file(format!(
                "{} already exists. Use --overwrite to replace it.",
                path.display()
            )));
        }
        tokio::fs::write(&path, generate_sample_webhook()).await?;
        info!("Generated webhook fixture: {}", path.display());
        println!("📄 Webhook fixture: {}", path.display());
    }

    if wants_config {
        let path = args.output_dir.join("sample-config.toml");
        if path.exists() && !args.overwrite {
            return Err(CliError::config_file(format!(
                "{} already exists. Use --overwrite to replace it.",
                path.display()
            )));
        }
        let config = release_regent_core::config::ReleaseRegentConfig::default();
        let toml_content = toml::to_string_pretty(&config)?;
        tokio::fs::write(&path, toml_content).await?;
        info!("Generated config fixture: {}", path.display());
        println!("📄 Config fixture: {}", path.display());
    }

    println!("✅ Test data generated in {}", args.output_dir.display());
    Ok(())
}

/// Execute the test command
async fn execute_test(args: TestArgs) -> CliResult<()> {
    use release_regent_core::{changelog::ChangelogGenerator, versioning::VersionCalculator};

    info!("Testing conventional commit parsing and changelog generation");
    debug!("Test args: {:?}", args);

    // Get commit messages from git log
    let commits = get_recent_commits(args.commits, args.from.as_deref()).await?;

    if commits.is_empty() {
        println!("No commits found to analyze.");
        return Ok(());
    }

    println!("Analyzing {} commits...\n", commits.len());

    // Parse conventional commits
    let parsed_commits = VersionCalculator::parse_conventional_commits(&commits);

    if args.verbose {
        println!("=== Parsed Commits ===");
        for commit in &parsed_commits {
            println!(
                "• {} ({}): {}",
                commit.commit_type,
                commit.scope.as_deref().unwrap_or("no scope"),
                commit.description
            );
            if commit.breaking_change {
                println!("  ⚠️  BREAKING CHANGE");
            }
            println!("  SHA: {}", commit.sha);
            println!();
        }
    }

    // Calculate version bump
    let current_version = args.current_version.clone();
    let calculator = if let Some(current) = args.current_version {
        let version = VersionCalculator::parse_version(&current).map_err(|e| {
            CliError::invalid_argument("current_version", format!("Invalid current version: {e}"))
        })?;
        VersionCalculator::new(Some(version))
    } else {
        VersionCalculator::new(None)
    };

    match calculator.calculate_next_version(&parsed_commits) {
        Ok(next_version) => {
            println!("=== Version Calculation ===");
            if let Some(current) = current_version {
                println!("Current version: {current}");
            } else {
                println!("Current version: (none - initial release)");
            }
            println!("Next version: {next_version}");
            println!();
        }
        Err(e) => {
            println!("Version calculation failed: {e}");
        }
    }

    // Generate changelog
    let generator = ChangelogGenerator::new();
    let changelog = generator.generate_changelog(&parsed_commits);

    println!("=== Generated Changelog ===");
    match changelog {
        Ok(text) => println!("{text}"),
        Err(e) => println!("Changelog generation failed: {e}"),
    }

    Ok(())
}

/// Generate a sample webhook payload for testing.
///
/// The payload represents a pull request merged event and is structured to pass
/// `rr run --event-type pull_request_merged --event-file <file>` without errors.
/// It includes the `installation` object so that production mode does not fail
/// with an authentication error due to a missing installation ID.
fn generate_sample_webhook() -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "action": "closed",
        "number": 42,
        "pull_request": {
            "id": 123_456_789,
            "number": 42,
            "state": "closed",
            "title": "feat: add new feature",
            "body": "This PR adds a new feature to the application.\n\n## Changes\n- Added feature X\n- Updated documentation",
            "merged": true,
            "user": { "login": "release-regent[bot]", "type": "Bot" },
            "merge_commit_sha": "abc123def456789",
            // `head.repo` and `base.repo` must both carry the same `full_name`:
            // Release Regent ignores pull requests whose head is not in the base
            // repository (fork PRs).
            "base": {
                "ref": "main",
                "sha": "def456789abc123",
                "repo": {
                    "id": 987_654_321,
                    "full_name": "owner/test-repo"
                }
            },
            "head": {
                "ref": "feature/new-feature",
                "sha": "789abc123def456",
                "repo": {
                    "id": 987_654_321,
                    "full_name": "owner/test-repo"
                }
            }
        },
        "repository": {
            "id": 987_654_321,
            "name": "test-repo",
            "full_name": "owner/test-repo",
            "owner": {
                "login": "owner",
                "id": 1_000_000,
                "type": "User"
            },
            "default_branch": "main",
            "private": false,
            "html_url": "https://github.com/owner/test-repo",
            "clone_url": "https://github.com/owner/test-repo.git",
            "ssh_url": "git@github.com:owner/test-repo.git"
        },
        // GitHub App installation context — required for production-mode authentication.
        // Replace 12345678 with the real installation ID from your GitHub App settings.
        "installation": {
            "id": 12_345_678,
            "node_id": "MDIzOkludGVncmF0aW9uSW5zdGFsbGF0aW9uMTIzNDU2Nzg="
        },
        "sender": {
            "login": "owner",
            "id": 1_000_000,
            "type": "User"
        }
    })).unwrap_or_else(|_| "{}".to_string())
}

/// Set up logging based on verbosity level
fn setup_logging(verbose: bool) {
    let filter = if verbose { "debug" } else { "info" };

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_file(false)
                .with_line_number(false),
        )
        .with(tracing_subscriber::EnvFilter::new(filter))
        .init();
}

/// Main entry point for the CLI application
#[tokio::main]
#[allow(clippy::result_large_err)] // CliError is intentionally large
async fn main() -> CliResult<()> {
    let cli = Cli::parse();

    // Initialize logging
    setup_logging(cli.verbose);

    info!("Starting Release Regent CLI");
    debug!("Parsed CLI arguments: {:?}", cli);

    // Execute the command
    match cli.command {
        Commands::Init(args) => execute_init(args).await,
        Commands::Run(args) => execute_run(args).await,
        Commands::Test(args) => execute_test(args).await,
        Commands::Generate(args) => execute_generate(args).await,
    }
}

/// Get recent commits from git log
#[allow(clippy::unused_async)] // signature is async to stay consistent with other execute_* functions
async fn get_recent_commits(count: usize, from: Option<&str>) -> CliResult<Vec<(String, String)>> {
    use std::process::Command;

    let mut cmd = Command::new("git");
    cmd.arg("log").arg("--oneline").arg(format!("-{count}"));

    if let Some(from_sha) = from {
        cmd.arg(format!("{from_sha}..HEAD"));
    }

    let output = cmd.output()
        .map_err(|e| CliError::command_execution(
            "git",
            format!("Failed to execute git command. Make sure git is installed and you're in a git repository. Error: {e}"),
        ))?;

    if !output.status.success() {
        let error_msg = String::from_utf8_lossy(&output.stderr);
        return Err(CliError::command_execution(
            "git",
            format!("Git command failed: {error_msg}"),
        ));
    }

    let output_str = String::from_utf8_lossy(&output.stdout);
    let commits: Vec<(String, String)> = output_str
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.splitn(2, ' ').collect();
            if parts.len() == 2 {
                Some((parts[0].to_string(), parts[1].to_string()))
            } else {
                None
            }
        })
        .collect();

    Ok(commits)
}
