use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context as _, anyhow, bail};
use clap::{ArgAction, Parser, Subcommand};

use crate::Mount;

/// Command line interface for omnia.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Show more detail, once per level. Each `-v` raises the process
    /// tracing level one step from the mode's default: a command starts at
    /// `info`, a server at `warn`.
    #[arg(short, long, action = ArgAction::Count, global = true, conflicts_with = "quiet")]
    verbose: u8,

    /// Show less detail, once per level. Each `-q` lowers the process tracing
    /// level one step from the mode's default.
    #[arg(short, long, action = ArgAction::Count, global = true)]
    quiet: u8,
}

#[derive(Subcommand)]
enum Command {
    /// Run a guest (single-file shorthand) or a manifest-driven deployment.
    Run {
        /// The path to the wasm file to run. The file can either be a
        /// serialized (pre-compiled) wasmtime `Component` or standard
        /// WASI component. Optional when `--manifest` (or `OMNIA_MANIFEST`)
        /// names a deployment manifest instead.
        wasm: Option<PathBuf>,

        /// Path to a deployment manifest (`omnia.toml`) describing a multi-guest
        /// deployment. Falls back to the `OMNIA_MANIFEST` environment variable.
        #[arg(short, long)]
        manifest: Option<PathBuf>,

        /// Preopen a host directory into the guest sandbox (repeatable).
        /// Format: `path=<host-path>[,name=<guest-name>][,writable]`; `name`
        /// defaults to `.`. Layered on top of the mounts of whichever
        /// manifest the run selects; a matching guest-visible name overrides
        /// the manifest mount (last-wins).
        #[arg(long = "mount", value_parser = parse_mount)]
        mounts: Vec<Mount>,

        /// Pass a host environment variable to every guest (repeatable). A
        /// name ending in `*` passes every variable it prefixes, and `*`
        /// alone passes them all. Quote a pattern so the shell does not
        /// expand it. Added to the `[env] inherit` of whichever manifest the
        /// run selects.
        #[arg(long = "env", value_name = "NAME")]
        env: Vec<String>,

        /// Arguments for the command guest (everything after `--`). Its
        /// `wasi:cli/run` reads them as `wasi:cli/environment`'s
        /// `get-arguments`, after the program name the runtime supplies as
        /// `args[0]`. No other guest sees them, and a server refuses them.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Compile the specified wasm32-wasip3 component.
    Compile {
        /// The path to the wasm file to compile.
        wasm: PathBuf,

        /// Where to write the artifact: a file path, or an existing directory
        /// the artifact lands in as `<input stem>.bin`. Without it, the
        /// artifact is written to stdout.
        #[arg(short, long)]
        output: Option<PathBuf>,

        /// The target triple the artifact runs on; the host's when unset.
        #[arg(short, long)]
        target: Option<String>,
    },
}

fn parse_mount(spec: &str) -> anyhow::Result<Mount> {
    let mut path = None;
    let mut name = None;
    let mut writable = None;

    for token in spec.split(',').map(str::trim).filter(|token| !token.is_empty()) {
        match token.split_once('=') {
            Some(("path", value)) => set_once(&mut path, PathBuf::from(value), "path", spec)?,
            Some(("name", value)) => set_once(&mut name, value.to_owned(), "name", spec)?,
            Some(("writable", value)) => {
                let parsed = value
                    .parse()
                    .with_context(|| format!("mount `writable` expects a bool, got `{value}`"))?;
                set_once(&mut writable, parsed, "writable", spec)?;
            }
            Some((key, _)) => bail!("unknown mount key `{key}` in `--mount {spec}`"),
            None if token == "writable" => set_once(&mut writable, true, "writable", spec)?,
            None => set_once(&mut path, PathBuf::from(token), "path", spec)?,
        }
    }

    Ok(Mount {
        name: name.unwrap_or_else(|| ".".to_owned()),
        path: path
            .with_context(|| format!("mount `--mount {spec}` is missing `path=<host-path>`"))?,
        writable: writable.unwrap_or(false),
    })
}

fn set_once<T>(slot: &mut Option<T>, value: T, key: &str, spec: &str) -> anyhow::Result<()> {
    if slot.is_some() {
        bail!("mount `--mount {spec}` sets the {key} more than once");
    }
    *slot = Some(value);
    Ok(())
}

#[derive(Debug)]
pub(super) enum Plan {
    Run(RunPlan),
    Compile(CompilePlan),
}

#[derive(Debug)]
pub(super) struct RunPlan {
    pub(super) source: RunSource,
    pub(super) mounts: Vec<Mount>,
    pub(super) env: Vec<String>,
    pub(super) verbose: u8,
    pub(super) quiet: u8,
    pub(super) args: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RunSource {
    Manifest(PathBuf),
    Wasm(PathBuf),
    CompiledIn,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CompilePlan {
    pub(super) wasm: PathBuf,
    pub(super) output: Option<PathBuf>,
    pub(super) target: Option<String>,
}

#[derive(Debug)]
pub(super) enum PlanError {
    Usage(clap::Error),
    Fatal(anyhow::Error),
}

impl From<anyhow::Error> for PlanError {
    fn from(error: anyhow::Error) -> Self {
        Self::Fatal(error)
    }
}

pub(super) fn plan(
    argv: impl IntoIterator<Item = OsString>, omnia_manifest: Option<OsString>,
    has_compiled_in: bool,
) -> Result<Plan, PlanError> {
    let Cli {
        command,
        verbose,
        quiet,
    } = Cli::try_parse_from(argv).map_err(PlanError::Usage)?;
    match command {
        Command::Run {
            wasm,
            manifest,
            mounts,
            env,
            args,
        } => {
            let manifest = manifest.or_else(|| omnia_manifest.map(PathBuf::from));
            let source = match (manifest, wasm) {
                (Some(manifest), _) => RunSource::Manifest(manifest),
                (None, Some(wasm)) => RunSource::Wasm(wasm),
                (None, None) if has_compiled_in => RunSource::CompiledIn,
                (None, None) => {
                    return Err(PlanError::Fatal(anyhow!(
                        "no guest specified: pass a <wasm> path, or --manifest <omnia.toml> (or \
                         set OMNIA_MANIFEST)"
                    )));
                }
            };
            Ok(Plan::Run(RunPlan {
                source,
                mounts,
                env,
                verbose,
                quiet,
                args,
            }))
        }
        Command::Compile { wasm, output, target } => {
            Ok(Plan::Compile(CompilePlan { wasm, output, target }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(
        argv: &[&str], omnia_manifest: Option<&str>, has_compiled_in: bool,
    ) -> Result<Plan, PlanError> {
        plan(argv.iter().map(OsString::from), omnia_manifest.map(OsString::from), has_compiled_in)
    }

    fn planned(result: Result<Plan, PlanError>) -> RunPlan {
        let Plan::Run(plan) = result.expect("expected a plan") else {
            panic!("expected a run plan");
        };
        plan
    }

    fn usage(result: Result<Plan, PlanError>) -> String {
        let PlanError::Usage(error) = result.expect_err("expected a usage error") else {
            panic!("expected a usage error, not a startup failure");
        };
        error.to_string()
    }

    #[test]
    fn run_mounts() {
        let plan = planned(run(
            &[
                "bin",
                "run",
                "x.wasm",
                "--mount",
                "path=workspace,name=.,writable",
                "--mount",
                "workspace",
                "--mount",
                "workspace,writable",
            ],
            None,
            false,
        ));
        assert_eq!(
            plan.mounts,
            vec![
                Mount {
                    name: ".".to_owned(),
                    path: PathBuf::from("workspace"),
                    writable: true
                },
                Mount {
                    name: ".".to_owned(),
                    path: PathBuf::from("workspace"),
                    writable: false
                },
                Mount {
                    name: ".".to_owned(),
                    path: PathBuf::from("workspace"),
                    writable: true
                },
            ]
        );

        let error =
            usage(run(&["bin", "run", "x.wasm", "--mount", "name=.,writable"], None, false));
        assert!(error.contains("missing `path=<host-path>`"), "{error}");

        let error = usage(run(&["bin", "run", "x.wasm", "--mount", "path=x,bogus=1"], None, false));
        assert!(error.contains("unknown mount key `bogus`"), "{error}");

        let repeated = [
            ("a,path=b", "path"),
            ("path=a,path=b", "path"),
            ("path=a,name=x,name=y", "name"),
            ("path=a,writable,writable=false", "writable"),
            ("path=a,b", "path"),
            ("a,b", "path"),
        ];
        for (spec, key) in repeated {
            let error = usage(run(&["bin", "run", "x.wasm", "--mount", spec], None, false));
            assert!(error.contains(&format!("sets the {key} more than once")), "{spec}: {error}");
        }
    }

    #[test]
    fn run_env() {
        let plan = planned(run(
            &["bin", "run", "x.wasm", "--env", "HOME", "--env", "ORDERS_*", "--", "--env", "GUEST"],
            None,
            false,
        ));
        assert_eq!(plan.env, ["HOME", "ORDERS_*"]);
        assert_eq!(plan.args, ["--env", "GUEST"], "after `--`, `--env` is the guest's");
    }

    #[test]
    fn run_sources() {
        let manifest = RunSource::Manifest(PathBuf::from("omnia.toml"));
        let from_env = RunSource::Manifest(PathBuf::from("from_env.toml"));

        let plan =
            planned(run(&["bin", "run", "guest.wasm", "--manifest", "omnia.toml"], None, true));
        assert_eq!(plan.source, manifest);
        let plan = planned(run(&["bin", "run", "guest.wasm"], Some("from_env.toml"), false));
        assert_eq!(plan.source, from_env);
        let plan =
            planned(run(&["bin", "run", "--manifest", "omnia.toml"], Some("from_env.toml"), false));
        assert_eq!(plan.source, manifest);
        let plan = planned(run(&["bin", "run", "guest.wasm"], None, true));
        assert_eq!(plan.source, RunSource::Wasm(PathBuf::from("guest.wasm")));
        let plan = planned(run(&["bin", "run"], None, true));
        assert_eq!(plan.source, RunSource::CompiledIn);

        let PlanError::Fatal(error) = run(&["bin", "run"], None, false).expect_err("no run source")
        else {
            panic!("expected a startup failure");
        };
        let error = format!("{error:#}");
        assert!(error.contains("no guest specified"), "{error}");
    }
}
