//! The complete command-line surface.
//!
//! Every accepted command, option and value lives here, so the parser is the
//! single description of what `aps` accepts. Mutually exclusive and dependent
//! options are expressed as clap relationships rather than as checks scattered
//! through the command bodies.

use crate::Result;
use clap::{
    Args, CommandFactory as _, Parser, Subcommand, ValueEnum, builder::NonEmptyStringValueParser,
};
use std::{collections::BTreeSet, env, path::PathBuf};

/// What the parser concluded about this invocation.
pub enum Invocation {
    /// Run a command.
    Run(Box<Command>),
    /// Write terminal output — help or the version — to stdout and stop.
    Print(String),
    /// Write a usage diagnostic to stderr and stop with a nonzero status.
    Usage(String),
}

/// Parse the process arguments into an invocation.
///
/// # Errors
/// Returns an error for arguments that are not valid UTF-8, or for a repeated
/// option. Usage problems clap reports are returned as [`Invocation::Usage`],
/// not as errors, so the caller can honour clap's exit convention.
pub fn parse() -> Result<Invocation> {
    let arguments = arguments()?;
    reject_repeated_options(&arguments)?;
    match Cli::try_parse_from(std::iter::once("aps".to_owned()).chain(arguments)) {
        Ok(Cli { command: None }) => Ok(Invocation::Print(
            Cli::command().render_long_help().to_string(),
        )),
        Ok(Cli {
            command: Some(command),
        }) => Ok(Invocation::Run(Box::new(command))),
        Err(error) if error.use_stderr() => Ok(Invocation::Usage(error.render().to_string())),
        Err(error) => Ok(Invocation::Print(error.render().to_string())),
    }
}

fn arguments() -> Result<Vec<String>> {
    env::args_os()
        .skip(1)
        .map(|argument| {
            argument
                .into_string()
                .map_err(|_| "arguments must be valid UTF-8".into())
        })
        .collect()
}

/// Refuse a repeated option instead of letting the last occurrence quietly win.
///
/// Every option this CLI accepts is single-valued or comma-separated, so a
/// repeat is always a mistake — and a deployment is not the place to guess
/// which of two conflicting values the caller meant.
fn reject_repeated_options(arguments: &[String]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for argument in arguments {
        if argument == "--" {
            break;
        }
        let Some(name) = argument.strip_prefix("--") else {
            continue;
        };
        let name = name.split('=').next().unwrap_or(name);
        if !name.is_empty() && !seen.insert(name) {
            return Err(format!("duplicate option --{name}").into());
        }
    }
    Ok(())
}

/// Apsides — compiled reactive GitOps for Kubernetes.
///
/// compile emits validated plans and a Rust controller project.
/// build produces a pinned Linux OCI image, native binary, SBOM and compiler closure.
/// deploy builds the program's controller if needed and runs it, with its RBAC,
/// in the current kubeconfig context.
// This comment is the text `aps --help` prints, so it is prose for a reader at
// a terminal rather than rustdoc; backticks would show up verbatim.
#[allow(clippy::doc_markdown)]
#[derive(Parser, Debug)]
#[command(name = "aps", version, verbatim_doc_comment)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Create a TypeScript authoring project.
    Init(Init),
    /// Refresh the source lock for an authoring program.
    Lock(Lock),
    /// Custom resource definition tooling.
    Crds {
        #[command(subcommand)]
        command: Crds,
    },
    /// Validate compiled IR.
    Check(Check),
    /// Compile a program into a validated artifact.
    Compile(Compile),
    /// Compile a program and build its native controller image.
    Build(Build),
    /// Run the generated reactor tests; `--cluster` adds the Kubernetes cases.
    Test(Test),
    /// Check artifact integrity and recompute its plan.
    Verify(Verify),
    /// Assemble an unsigned release from a verified artifact.
    Release(Release),
    /// Build the program's controller if needed and deploy it, with its RBAC,
    /// to the current kubeconfig context.
    Deploy(Deploy),
    /// Compare two deployment surfaces and evaluate an optional review policy.
    Diff(Diff),
}

#[derive(Args, Debug)]
pub struct Init {
    /// Directory to initialize.
    #[arg(long, default_value = ".")]
    pub directory: PathBuf,
}

#[derive(Args, Debug)]
pub struct Lock {
    /// Authoring entry point.
    #[arg(long, default_value = "program.tsx")]
    pub source: PathBuf,
    /// Additional modules to lock.
    #[arg(long, value_delimiter = ',', value_parser = NonEmptyStringValueParser::new())]
    pub modules: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum Crds {
    /// Import a custom resource definition into the authoring model.
    Fetch(CrdsFetch),
}

#[derive(Args, Debug)]
pub struct CrdsFetch {
    /// Definition source URL.
    #[arg(long)]
    pub url: String,
    /// Resource kind to import.
    #[arg(long)]
    pub kind: String,
    /// Generated model destination.
    #[arg(long)]
    pub output: PathBuf,
    /// Definition version to select.
    #[arg(long)]
    pub version: Option<String>,
}

#[derive(Args, Debug)]
pub struct Check {
    /// Compiled IR to validate.
    #[arg(long)]
    pub ir: PathBuf,
}

#[derive(Args, Debug)]
pub struct Compile {
    /// Authoring entry point to compile.
    #[arg(long)]
    pub source: PathBuf,
    /// Fresh artifact directory.
    #[arg(long)]
    pub output: PathBuf,
}

#[derive(Args, Debug)]
pub struct Build {
    /// Authoring entry point. Build always binds the source compiler closure.
    #[arg(long)]
    pub source: PathBuf,
    /// Fresh artifact directory.
    #[arg(long)]
    pub output: PathBuf,
    /// Build profile file pinning the builder and runtime images, platform,
    /// SBOM tool and source date epoch. Without it, the profile is derived
    /// from this aps's pins, the host architecture and cargo-cyclonedx on PATH.
    #[arg(long)]
    pub profile: Option<PathBuf>,
    /// Cargo cache reuse for the native build.
    #[arg(long, value_enum, default_value_t = Cache::Enabled)]
    pub cache: Cache,
    /// IR projection to build.
    #[arg(long, value_enum, default_value_t = Mode::Production)]
    pub mode: Mode,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cache {
    Enabled,
    Disabled,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Production,
    Fixture,
}

#[derive(Args, Debug)]
pub struct Test {
    /// Compiled IR whose scenario plan to run.
    #[arg(long, required_unless_present = "release", conflicts_with = "release")]
    pub ir: Option<PathBuf>,
    /// Fixture release whose scenario plan to run.
    #[arg(long)]
    pub release: Option<PathBuf>,
    /// Also run the cases that need Kubernetes, on a disposable kind cluster.
    #[arg(long, requires_all = ["release", "fixture_image"])]
    pub cluster: bool,
    /// OCI archive of the workload fixture image, as
    /// `scripts/reactor_fixture.sh` saves it with podman or Docker.
    #[arg(long, requires = "cluster")]
    pub fixture_image: Option<PathBuf>,
    /// A CRD manifest for a custom resource the program manages; repeat for
    /// each manifest.
    #[arg(long = "crd", value_name = "PATH", requires = "cluster")]
    pub crds: Vec<PathBuf>,
    /// Leave the cluster running after the run, for inspection.
    #[arg(long, requires = "cluster")]
    pub keep_cluster: bool,
    /// Fresh directory for `results.json` and `junit.xml`.
    #[arg(long)]
    pub output: PathBuf,
}

#[derive(Args, Debug)]
pub struct Verify {
    /// Artifact directory to check.
    #[arg(long)]
    pub artifact: PathBuf,
}

#[derive(Args, Debug)]
pub struct Release {
    /// Verified artifact directory.
    #[arg(long)]
    pub artifact: PathBuf,
    /// Native controller binary.
    #[arg(long)]
    pub binary: PathBuf,
    /// Controller image tarball.
    #[arg(long)]
    pub oci: PathBuf,
    /// Image reference recorded in the release manifest.
    #[arg(long)]
    pub image: String,
    /// Image platform recorded in the release manifest.
    #[arg(long)]
    pub platform: String,
    /// Source repository recorded in the release manifest.
    #[arg(long)]
    pub repository: String,
    /// Source commit recorded in the release manifest.
    #[arg(long)]
    pub commit: String,
    /// Final build inputs, including the compiler closure digest.
    #[arg(long)]
    pub build_inputs: PathBuf,
    /// Software bill of materials.
    #[arg(long)]
    pub sbom: PathBuf,
    /// Fresh release directory.
    #[arg(long)]
    pub output: PathBuf,
}

#[derive(Args, Debug)]
pub struct Deploy {
    /// Authoring entry point to deploy.
    #[arg(long, default_value = "program.tsx")]
    pub source: PathBuf,
    /// Build directory, reused between deploys. Defaults to `.apsides/deploy`
    /// beside the source.
    #[arg(long)]
    pub output: Option<PathBuf>,
    /// Build profile file, as for `aps build`. Without it, the profile is
    /// derived from this aps's builder and runtime base pins, the host
    /// architecture and `cargo-cyclonedx` on `PATH`.
    #[arg(long)]
    pub profile: Option<PathBuf>,
    /// Registry repository to push the controller image to. Required unless
    /// the current context is a kind cluster, whose nodes receive the image
    /// directly.
    #[arg(long, value_parser = NonEmptyStringValueParser::new())]
    pub image: Option<String>,
    /// Build if needed and print the objects that would be applied, without
    /// contacting the cluster or moving the image.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct Diff {
    /// Base deployment surface: an artifact directory or a `surface.json` file.
    #[arg(long)]
    pub base: PathBuf,
    /// Head deployment surface: an artifact directory or a `surface.json` file.
    #[arg(long)]
    pub head: PathBuf,
    /// Output format.
    #[arg(long, value_enum, default_value_t = DiffFormat::Markdown)]
    pub format: DiffFormat,
    /// Review policy naming the diff conditions that require approval.
    #[arg(long)]
    pub policy: Option<PathBuf>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffFormat {
    Markdown,
    Json,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> std::result::Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("aps").chain(arguments.iter().copied()))
    }

    #[test]
    fn the_declared_surface_matches_the_documented_commands() {
        Cli::command().debug_assert();
    }

    #[test]
    fn ambiguous_arguments_fail_closed() {
        assert!(
            reject_repeated_options(&["--ir".into(), "a".into(), "--ir".into(), "b".into()])
                .is_err()
        );
        assert!(reject_repeated_options(&["--ir=a".into(), "--ir".into(), "b".into()]).is_err());
        assert!(
            reject_repeated_options(&["--ir".into(), "a".into(), "--output".into(), "b".into()])
                .is_ok()
        );
        // A value after `--` is data, not an option.
        assert!(
            reject_repeated_options(&["--ir".into(), "a".into(), "--".into(), "--ir".into()])
                .is_ok()
        );

        assert!(parse(&["check", "--ir"]).is_err(), "option without a value");
        assert!(parse(&["compile", "--output", "out"]).is_err(), "no input");
        assert!(
            parse(&["compile", "--ir", "a", "--output", "out"]).is_err(),
            "compiled IR is not an authoring input"
        );
        assert!(parse(&["plan", "--ir", "a", "--ceiling", "c"]).is_err());
        assert!(parse(&["nonesuch"]).is_err(), "unknown command");
    }

    #[test]
    fn compile_and_build_do_not_share_each_others_options() {
        assert!(parse(&["compile", "--source", "a", "--output", "o"]).is_ok());
        // Image-build options belong to build alone.
        assert!(
            parse(&[
                "compile",
                "--source",
                "a",
                "--output",
                "o",
                "--profile",
                "p"
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "compile", "--source", "a", "--output", "o", "--cache", "disabled"
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "compile", "--source", "a", "--output", "o", "--mode", "fixture"
            ])
            .is_err()
        );
        // Build binds the source compiler closure, so raw IR is not an input.
        assert!(parse(&["build", "--ir", "a", "--output", "o"]).is_err());
        assert!(parse(&["build", "--source", "a", "--output", "o"]).is_ok());
    }

    #[test]
    fn deploy_defaults_to_the_program_beside_the_caller() -> Result<()> {
        let Some(Command::Deploy(deploy)) = parse(&["deploy"])?.command else {
            return Err("deploy did not parse".into());
        };
        assert_eq!(deploy.source, PathBuf::from("program.tsx"));
        assert!(deploy.output.is_none() && deploy.profile.is_none() && deploy.image.is_none());
        assert!(!deploy.dry_run);
        let Some(Command::Deploy(deploy)) = parse(&[
            "deploy",
            "--source",
            "examples/events/program.tsx",
            "--image",
            "registry.example/apsides/events",
            "--dry-run",
        ])?
        .command
        else {
            return Err("deploy did not parse".into());
        };
        assert_eq!(
            deploy.image.as_deref(),
            Some("registry.example/apsides/events")
        );
        assert!(deploy.dry_run);
        assert!(parse(&["deploy", "--image", ""]).is_err(), "empty image");
        assert!(parse(&["deploy", "--artifact", "dist"]).is_err());
        assert!(parse(&["verify-release", "--artifact", "r"]).is_err());
        assert!(parse(&["audit", "--domain", "d"]).is_err());
        Ok(())
    }

    #[test]
    fn comma_separated_lists_reject_empty_entries() -> Result<()> {
        assert!(parse(&["lock", "--modules", "a,,b"]).is_err());
        let Some(Command::Lock(lock)) = parse(&["lock", "--modules", "a,b"])?.command else {
            return Err("lock did not parse".into());
        };
        assert_eq!(lock.modules, ["a", "b"]);
        assert_eq!(lock.source, PathBuf::from("program.tsx"));
        Ok(())
    }

    #[test]
    fn cluster_tests_need_a_fixture_release_and_image() -> Result<()> {
        assert!(parse(&["test", "--ir", "ir.json", "--output", "o"]).is_ok());
        assert!(parse(&["test", "--release", "r", "--output", "o"]).is_ok());
        assert!(parse(&["test", "--output", "o"]).is_err(), "no plan");
        assert!(
            parse(&["test", "--ir", "i", "--release", "r", "--output", "o"]).is_err(),
            "two plans"
        );
        assert!(
            parse(&["test", "--ir", "i", "--cluster", "--output", "o"]).is_err(),
            "raw IR has no controller image to run"
        );
        assert!(
            parse(&["test", "--release", "r", "--cluster", "--output", "o"]).is_err(),
            "no fixture image"
        );
        assert!(
            parse(&["test", "--release", "r", "--keep-cluster", "--output", "o"]).is_err(),
            "cluster options need --cluster"
        );
        let Some(Command::Test(test)) = parse(&[
            "test",
            "--release",
            "r",
            "--cluster",
            "--fixture-image",
            "f.tar",
            "--crd",
            "a,1.yaml",
            "--crd",
            "b.yaml",
            "--output",
            "o",
        ])?
        .command
        else {
            return Err("test did not parse".into());
        };
        assert!(test.cluster && !test.keep_cluster);
        assert_eq!(
            test.crds,
            [PathBuf::from("a,1.yaml"), PathBuf::from("b.yaml")]
        );
        Ok(())
    }

    #[test]
    fn crds_import_is_reachable_only_through_its_subcommand() {
        assert!(parse(&["crds"]).is_err());
        assert!(parse(&["crds", "--url", "u", "--kind", "k", "--output", "o"]).is_err());
        assert!(
            parse(&[
                "crds", "fetch", "--url", "u", "--kind", "k", "--output", "o"
            ])
            .is_ok()
        );
    }

    #[test]
    fn diff_needs_base_and_head_and_defaults_to_markdown() -> Result<()> {
        assert!(parse(&["diff", "--base", "b"]).is_err(), "no head");
        assert!(parse(&["diff", "--head", "h"]).is_err(), "no base");
        let Some(Command::Diff(diff)) = parse(&["diff", "--base", "b", "--head", "h"])?.command
        else {
            return Err("diff did not parse".into());
        };
        assert_eq!(diff.format, DiffFormat::Markdown);
        assert!(diff.policy.is_none());
        Ok(())
    }

    #[test]
    fn diff_accepts_an_explicit_format_and_policy() -> Result<()> {
        let Some(Command::Diff(diff)) = parse(&[
            "diff", "--base", "b", "--head", "h", "--format", "json", "--policy", "p",
        ])?
        .command
        else {
            return Err("diff did not parse".into());
        };
        assert_eq!(diff.format, DiffFormat::Json);
        assert_eq!(diff.policy.as_deref(), Some(std::path::Path::new("p")));
        assert!(parse(&["diff", "--base", "b", "--head", "h", "--format", "yaml"]).is_err());
        Ok(())
    }
}
