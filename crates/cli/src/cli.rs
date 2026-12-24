//! The complete command-line surface.
//!
//! Every accepted command, option and value lives here, so the parser is the
//! single description of what `aps` accepts. Mutually exclusive and dependent
//! options are expressed as clap relationships rather than as checks scattered
//! through the command bodies.

pub mod fleet;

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
/// single-valued option. Usage problems clap reports are returned as [`Invocation::Usage`],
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

/// Permit one path per CRD. Keep single-valued options and comma-separated
/// lists unambiguous, especially when choosing a deployment target.
fn reject_repeated_options(arguments: &[String]) -> Result<()> {
    let mut seen = BTreeSet::new();
    let accepts_crds = matches!(
        arguments.first().map(String::as_str),
        Some("check" | "test")
    );
    for argument in arguments {
        if argument == "--" {
            break;
        }
        let Some(name) = argument.strip_prefix("--") else {
            continue;
        };
        let name = name.split('=').next().unwrap_or(name);
        if accepts_crds && name == "crd" {
            continue;
        }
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
/// deploy reads dist/apsides by default and stores nothing on the cluster but
/// the controller and its access.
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
    /// Discover and compile independently enrolled deployment targets.
    Fleet {
        #[command(subcommand)]
        command: fleet::Action,
    },
    /// Create a TypeScript authoring project.
    Init(Init),
    /// Restore the ignored editor SDK and imported CRD types after a checkout.
    Prepare(Prepare),
    /// Turn rendered YAML or JSON into a locked TypeScript project.
    Import(Import),
    /// Emit validated static manifests for a `GitOps` owner or `kubectl`.
    Render(Render),
    /// Refresh the source lock for an authoring program.
    Lock(Lock),
    /// Custom resource definition tooling.
    Crds {
        #[command(subcommand)]
        command: Crds,
    },
    /// Validate locked TypeScript or compiled IR without publishing an artifact.
    Check(Check),
    /// Check local edits against policy and an optional base without changing the lock.
    Preview(Preview),
    /// Evaluate an independent Kubernetes policy profile on validated desired objects.
    Lint(Lint),
    /// Compile a program into a validated artifact.
    Compile(Compile),
    /// Compile a program and build its native controller image.
    Build(Build),
    /// Run the generated reactor tests; `--cluster` adds the Kubernetes cases.
    Test(Test),
    /// Check artifact integrity and recompute its plan.
    Verify(Verify),
    /// Check release integrity and provenance offline, as `aps deploy` does.
    VerifyRelease(VerifyRelease),
    /// Assemble an unsigned release from a verified artifact.
    Release(Release),
    /// Deploy a program's controller, then clean up what the program dropped.
    Deploy(Deploy),
    /// Read transition history. Audit output never grants lifecycle authority.
    Audit(Audit),
    /// Compare two deployment surfaces and evaluate an optional review policy.
    Diff(Diff),
}

#[derive(Args, Debug)]
pub struct Init {
    /// Directory to initialize.
    #[arg(long, default_value = ".")]
    pub directory: PathBuf,
    /// Start a static service for `aps render` with locked release values.
    #[arg(long)]
    pub gitops: bool,
}

#[derive(Args, Debug)]
pub struct Prepare {
    /// Existing project with a source lock.
    #[arg(long, default_value = ".")]
    pub directory: PathBuf,
    /// Original definitions for imported CRD types, including inline CRDs.
    #[arg(long)]
    pub api_resources: Option<PathBuf>,
}

pub const IMPORT_ID: &str = "imported";
pub const IMPORT_CONTROL: &str = "apsides-system";
pub const IMPORT_BINDING: &str = "local-fixture";
pub const IMPORT_POLICY: &str = "platform/imported";

#[derive(Args, Debug)]
pub struct Import {
    /// Rendered YAML or JSON. Use - to read stdin.
    #[arg(long, default_value = "-")]
    pub file: PathBuf,
    /// Destination for the new project. Existing project files are never overwritten.
    #[arg(long)]
    pub directory: PathBuf,
    /// Local YAML or JSON containing CRDs or Kubernetes `APIResourceList` documents.
    #[arg(long)]
    pub api_resources: Option<PathBuf>,
    /// Bind named release values to reviewed object identities and JSON Pointers.
    #[arg(long)]
    pub parameters: Option<PathBuf>,
    /// Report and omit optional null fields and quote numeric quantities on built-in objects.
    #[arg(long)]
    pub normalize: bool,
    /// Include generated source diagnostics in local stderr. May reveal private input.
    #[arg(long)]
    pub diagnostics: bool,
    /// Controller domain id.
    #[arg(long, default_value = IMPORT_ID)]
    pub id: String,
    /// Namespace for namespaced objects that omit metadata.namespace.
    #[arg(long, default_value = "default")]
    pub namespace: String,
    /// Separate namespace for controller state.
    #[arg(long, default_value = IMPORT_CONTROL)]
    pub control_namespace: String,
    /// Target identity written into the project.
    #[arg(long, default_value = IMPORT_BINDING)]
    pub cluster_binding: String,
    /// Platform policy reference written into the project.
    #[arg(long, default_value = IMPORT_POLICY)]
    pub policy_ref: String,
}

#[derive(Args, Debug)]
pub struct Render {
    /// Locked project entry. Defaults to program.tsx.
    #[arg(long, conflicts_with = "artifact")]
    pub source: Option<PathBuf>,
    /// Reuse a locally verified, production-mode compilation.
    #[arg(long)]
    pub artifact: Option<PathBuf>,
    /// Emit a YAML document stream or a Kubernetes JSON List.
    #[arg(long, value_enum, default_value_t = RenderFormat::Yaml)]
    pub format: RenderFormat,
    /// Publish a Kustomize root in a new directory and print its file digests.
    #[arg(long, conflicts_with = "format")]
    pub directory: Option<PathBuf>,
    /// Require the exact reviewed IR digest before writing any manifests.
    #[arg(long)]
    pub expect_ir_digest: Option<String>,
    /// Compare to a trusted static artifact. Requires --parameters.
    #[arg(long, requires = "parameters")]
    pub base: Option<PathBuf>,
    /// Permit only the selected scalar changes from this import parameter map.
    #[arg(long, requires = "base")]
    pub parameters: Option<PathBuf>,
    #[command(flatten)]
    pub policy: PolicyOptions,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderFormat {
    Yaml,
    Json,
}

#[derive(Args, Debug)]
pub struct Lock {
    /// TSX program or TypeScript policy entry point.
    #[arg(long, default_value = "program.tsx")]
    pub source: PathBuf,
    /// Additional modules to lock.
    #[arg(long, value_delimiter = ',', value_parser = NonEmptyStringValueParser::new())]
    pub modules: Vec<String>,
    /// Keep the previous lock's module list and update its reviewed digests.
    #[arg(long, conflicts_with = "modules")]
    pub refresh: bool,
    /// With --refresh, accept changes only to already locked *.values.json files.
    #[arg(long, requires = "refresh", conflicts_with = "modules")]
    pub values_only: bool,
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
    /// Compiled IR to validate offline.
    #[arg(
        long,
        required_unless_present = "source",
        conflicts_with_all = ["source", "fixture", "crds", "diagnostics"]
    )]
    pub ir: Option<PathBuf>,
    /// Check a locked TSX source including its handler contracts.
    #[arg(long)]
    pub source: Option<PathBuf>,
    /// Validate the generic cluster fixture, coverage and CRDs without a build or cluster.
    #[arg(long, requires = "source")]
    pub fixture: bool,
    /// Exact CRD manifest used to generate a managed custom resource. Repeat for each file.
    #[arg(long = "crd", value_name = "PATH", requires = "fixture")]
    pub crds: Vec<PathBuf>,
    /// Include compiler messages in local stderr. May reveal private source.
    #[arg(long, requires = "source")]
    pub diagnostics: bool,
}

#[derive(Args, Debug)]
pub struct Lint {
    /// Locked TSX project. Defaults to program.tsx.
    #[arg(long, conflicts_with = "artifact")]
    pub source: Option<PathBuf>,
    /// Verified compilation. The application code is never evaluated.
    #[arg(long)]
    pub artifact: Option<PathBuf>,
    /// Validate an existing YAML or JSON inventory in a temporary project. Use - for stdin.
    #[arg(long, conflicts_with_all = ["source", "artifact"])]
    pub file: Option<PathBuf>,
    /// CRDs or Kubernetes `APIResourceList` documents for --file.
    #[arg(long, requires = "file", conflicts_with_all = ["source", "artifact"])]
    pub api_resources: Option<PathBuf>,
    /// Default namespace for namespaced objects in --file.
    #[arg(
        long,
        requires = "file",
        conflicts_with_all = ["source", "artifact"],
        default_value = "default"
    )]
    pub namespace: String,
    /// Allow and report the same built-in conversions as aps import --normalize.
    #[arg(long, requires = "file", conflicts_with_all = ["source", "artifact"])]
    pub normalize: bool,
    /// Write the policy decision as JSON or a SARIF 2.1.0 code scanning report.
    #[arg(long, value_enum, default_value_t = LintFormat::Json)]
    pub format: LintFormat,
    /// Prefix artifact source locations with this project directory for SARIF.
    #[arg(long, requires = "artifact", conflicts_with_all = ["source", "file"])]
    pub source_root: Option<PathBuf>,
    #[command(flatten)]
    pub policy: PolicyOptions,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum LintFormat {
    Json,
    Sarif,
}

#[derive(Args, Debug)]
pub struct Preview {
    /// A TSX entry in a project with an existing source lock.
    #[arg(long, default_value = "program.tsx")]
    pub source: PathBuf,
    /// Compare deployment permissions and desired object paths with this verified artifact.
    #[arg(long)]
    pub base: Option<PathBuf>,
    #[command(flatten)]
    pub policy: PolicyOptions,
}

#[derive(Args, Debug)]
pub struct PolicyOptions {
    /// Built-in rules. Lint and preview default to production. Render checks
    /// policies when --profile or --rules is supplied.
    #[arg(long, value_parser = ["security", "reliability", "gitops", "production", "application"])]
    pub profile: Option<String>,
    /// Add platform policies from a separately locked TypeScript file.
    #[arg(long)]
    pub rules: Option<PathBuf>,
    /// Include local diagnostics. These can contain private source or object values.
    #[arg(long)]
    pub diagnostics: bool,
}

#[derive(Args, Debug)]
pub struct Compile {
    /// Authoring entry point to compile.
    #[arg(long)]
    pub source: PathBuf,
    /// Fresh artifact directory.
    #[arg(long)]
    pub output: PathBuf,
    /// Include local compiler diagnostics. These can contain private source or values.
    #[arg(long)]
    pub diagnostics: bool,
}

#[derive(Args, Debug)]
pub struct Build {
    /// Authoring entry point. Build always binds the source compiler closure.
    #[arg(long)]
    pub source: PathBuf,
    /// Fresh artifact directory.
    #[arg(long)]
    pub output: PathBuf,
    /// Include local compiler diagnostics. These can contain private source or values.
    #[arg(long)]
    pub diagnostics: bool,
    /// Pinned build profile.
    #[arg(long, default_value = "apsides.build.json")]
    pub profile: PathBuf,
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
    #[arg(
        long,
        required_unless_present = "release",
        conflicts_with_all = ["release", "cluster", "fixture_image", "crds", "keep_cluster"]
    )]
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
pub struct VerifyRelease {
    /// Release directory to verify.
    #[arg(long)]
    pub artifact: PathBuf,
    /// Trust policy to verify against.
    #[arg(long)]
    pub trust_policy: PathBuf,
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
    /// Source commit recorded in the release manifest; provenance must name the same commit.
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

/// Where a release is read from. Neither means `dist/apsides`.
#[derive(Args, Debug)]
pub struct ReleaseInput {
    /// Local release directory.
    #[arg(long, conflicts_with = "artifact_reference")]
    pub artifact: Option<PathBuf>,
    /// File holding an immutable OCI release reference.
    #[arg(long)]
    pub artifact_reference: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct Deploy {
    #[command(flatten)]
    pub release: ReleaseInput,
    /// What to do with objects the program applied before and no longer declares.
    #[arg(long, value_enum, default_value_t)]
    pub cleanup: Cleanup,
    /// Signature and compiler policy the release has to satisfy.
    #[arg(long)]
    pub trust_policy: Option<PathBuf>,
    /// Secrets in the control namespace that hold registry credentials for the
    /// controller image.
    #[arg(long, value_delimiter = ',', value_parser = NonEmptyStringValueParser::new())]
    pub image_pull_secrets: Vec<String>,
    /// Seconds to wait for the controller to apply the whole program.
    #[arg(long, default_value_t = 300)]
    pub timeout: u64,
}

#[derive(ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cleanup {
    /// Report them and change nothing.
    #[default]
    Audit,
    /// Delete them.
    Enforce,
}

#[derive(Args, Debug)]
pub struct Audit {
    /// Domain to look up.
    #[arg(long)]
    pub domain: String,
    /// Transition to look up.
    #[arg(long)]
    pub transition: String,
    /// Cluster binding of the protected registry.
    #[arg(long)]
    pub cluster_binding: String,
    /// Workload namespace.
    #[arg(long)]
    pub namespace: String,
    /// Control namespace.
    #[arg(long)]
    pub control_namespace: String,
}

#[derive(Args, Debug)]
pub struct Diff {
    /// Base deployment surface: an artifact directory or a `surface.json` file.
    #[arg(long)]
    pub base: PathBuf,
    /// Head deployment surface: an artifact directory or a `surface.json` file.
    #[arg(long)]
    pub head: PathBuf,
    /// Compare field paths too. Both inputs must be verified artifact directories.
    #[arg(long)]
    pub desired: bool,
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
    fn manifest_lint_has_one_input_and_explicit_conversion_options() {
        for args in [
            &["lint"][..],
            &["lint", "--source", "app.tsx"],
            &["lint", "--artifact", "plan"],
            &["lint", "--file", "-", "--namespace", "app", "--normalize"],
            &["lint", "--file", "out.yaml", "--api-resources", "apis.yaml"],
        ] {
            assert!(parse(args).is_ok(), "{args:?}");
        }
        for args in [
            &["lint", "--source", "app.tsx", "--file", "-"][..],
            &["lint", "--artifact", "plan", "--file", "out.yaml"],
            &["lint", "--artifact", "plan", "--normalize"],
            &["lint", "--namespace", "app"],
            &["lint", "--api-resources", "apis.yaml"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn fixture_validation_needs_a_program_and_explicit_manifest_inputs() {
        for command in ["check", "test"] {
            assert!(
                reject_repeated_options(&[
                    command.into(),
                    "--crd=a".into(),
                    "--crd".into(),
                    "b".into()
                ])
                .is_ok()
            );
            assert!(
                reject_repeated_options(&[command.into(), "--ir=a".into(), "--ir=b".into()])
                    .is_err()
            );
        }
        assert!(
            parse(&[
                "check",
                "--source",
                "p.tsx",
                "--fixture",
                "--crd",
                "a",
                "--crd",
                "b"
            ])
            .is_ok()
        );
        assert!(parse(&["check", "--ir", "ir.json", "--fixture"]).is_err());
        assert!(parse(&["check", "--ir", "ir.json", "--diagnostics"]).is_err());
        assert!(parse(&["check", "--source", "p.tsx", "--crd", "a"]).is_err());
    }

    #[test]
    fn values_only_refresh_cannot_select_new_modules() {
        assert!(parse(&["lock", "--values-only", "--refresh"]).is_ok());
        assert!(parse(&["lock", "--values-only"]).is_err());
        assert!(parse(&["lock", "--values-only", "--modules", "other.ts"]).is_err());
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
    fn deleting_dropped_objects_has_to_be_asked_for() -> Result<()> {
        let cleanup = |arguments: &[&str]| -> Result<Cleanup> {
            match parse(arguments)?.command {
                Some(Command::Deploy(deploy)) => Ok(deploy.cleanup),
                _ => Err("deploy did not parse".into()),
            }
        };
        assert_eq!(cleanup(&["deploy"])?, Cleanup::Audit);
        assert_eq!(cleanup(&["deploy", "--cleanup", "audit"])?, Cleanup::Audit);
        assert_eq!(
            cleanup(&["deploy", "--cleanup", "enforce"])?,
            Cleanup::Enforce
        );
        assert!(cleanup(&["deploy", "--cleanup", "off"]).is_err());
        Ok(())
    }

    #[test]
    fn capacity_resize_requires_an_explicit_transition() -> Result<()> {
        assert!(parse(&["fleet", "transition", "--capacity", "resize"]).is_err());
        assert!(
            parse(&[
                "fleet",
                "transition",
                "--capacity",
                "cancel",
                "--transition",
                "t"
            ])
            .is_err()
        );
        let Some(Command::Fleet {
            command: fleet::Action::Transition(transition),
        }) = parse(&[
            "fleet",
            "transition",
            "--capacity",
            "resize",
            "--transition",
            "t",
        ])?
        .command
        else {
            return Err("transition did not parse".into());
        };
        assert_eq!(transition.capacity, Some(fleet::Capacity::Resize));
        assert_eq!(transition.transition.as_deref(), Some("t"));
        Ok(())
    }

    #[test]
    fn a_local_artifact_and_an_oci_reference_are_mutually_exclusive() {
        assert!(
            parse(&[
                "deploy",
                "--artifact",
                "dist",
                "--artifact-reference",
                "ref.json"
            ])
            .is_err()
        );
        assert!(parse(&["deploy", "--artifact", "dist"]).is_ok());
        assert!(parse(&["deploy", "--artifact-reference", "ref.json"]).is_ok());
    }

    #[test]
    fn comma_separated_lists_reject_empty_entries() -> Result<()> {
        assert!(parse(&["lock", "--refresh", "--values-only"]).is_ok());
        assert!(parse(&["lock", "--values-only"]).is_err());
        assert!(parse(&["lock", "--refresh", "--values-only", "--modules", "new.ts"]).is_err());
        assert!(parse(&["lock", "--modules", "a,,b"]).is_err());
        assert!(parse(&["fleet", "transition", "--ownership-intents", "a,,b"]).is_err());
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
            parse(&[
                "test",
                "--ir",
                "i",
                "--cluster",
                "--fixture-image",
                "f.tar",
                "--output",
                "o"
            ])
            .is_err()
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
