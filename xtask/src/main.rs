//! Repository maintenance. Run with `cargo xtask <command>`.

mod policy;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "xtask")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Enforce the asset policy: the repository holds only small text files
    /// we wrote. Checks tracked and untracked-but-not-ignored files.
    Policy {
        /// Check only what is staged for commit (used by the pre-commit hook).
        #[arg(long)]
        staged: bool,
    },
    /// Run the local CI sequence: clippy, workspace tests, native launcher
    /// lint/tests, and PowerShell/Python script tests.
    Check {
        /// Run only the PowerShell and Python script test suites.
        #[arg(long, conflicts_with = "skip_scripts")]
        scripts_only: bool,
        /// Skip the PowerShell and Python script test suites.
        #[arg(long, conflicts_with = "scripts_only")]
        skip_scripts: bool,
    },
    /// Point git at .githooks/ so every commit runs the policy check.
    InstallHooks,
}

fn main() -> Result<()> {
    let root = workspace_root();
    match Cli::parse().command {
        Cmd::Policy { staged } => policy::run(&root, staged),
        Cmd::Check {
            scripts_only,
            skip_scripts,
        } => run_check(&root, scripts_only, skip_scripts),
        Cmd::InstallHooks => {
            let status = Command::new("git")
                .args(["config", "core.hooksPath", ".githooks"])
                .current_dir(&root)
                .status()
                .context("running git")?;
            anyhow::ensure!(
                status.success(),
                "git config failed (is this a git repository?)"
            );
            println!("hooks installed: commits now run `cargo xtask policy --staged`");
            Ok(())
        }
    }
}

fn run_step(root: &Path, program: &str, args: &[&str]) -> Result<()> {
    let label = format!("{program} {}", args.join(" "));
    println!("=== {label} ===");
    let status = Command::new(program)
        .args(args)
        .current_dir(root)
        .status()
        .with_context(|| format!("failed to launch `{label}`"))?;
    if !status.success() {
        match status.code() {
            Some(code) => bail!("command failed with exit code {code}: {label}"),
            None => bail!("command terminated by signal: {label}"),
        }
    }
    Ok(())
}

fn run_check(root: &Path, scripts_only: bool, skip_scripts: bool) -> Result<()> {
    if !scripts_only {
        // Keep aligned with .github/workflows/ci.yml `check` job.
        let steps: &[&[&str]] = &[
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--all-features",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
            &[
                "test",
                "--workspace",
                "--locked",
                "--",
                "--skip",
                "lds_sub_",
                "--skip",
                "wave_local_tests",
                "--skip",
                "med3_clamp_matches",
                "--skip",
                "minmax_nonzero_matches",
                "--skip",
                "parked_waiters_get_the_claim_after_release",
            ],
            &[
                "clippy",
                "--locked",
                "--manifest-path",
                "launcher-native/Cargo.toml",
                "--target-dir",
                "launcher-native/target",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
            &[
                "test",
                "--locked",
                "--manifest-path",
                "launcher-native/Cargo.toml",
                "--target-dir",
                "launcher-native/target",
            ],
        ];
        for args in steps {
            run_step(root, "cargo", args)?;
        }
    }
    if !skip_scripts {
        let scripts_dir = root.join("scripts");
        let mut ps_tests: Vec<PathBuf> = std::fs::read_dir(&scripts_dir)
            .with_context(|| format!("reading {}", scripts_dir.display()))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("test-") && n.ends_with(".ps1"))
            })
            .collect();
        ps_tests.sort();
        anyhow::ensure!(
            !ps_tests.is_empty(),
            "no PowerShell test scripts found under scripts/"
        );
        for script in &ps_tests {
            let script_str = script
                .to_str()
                .with_context(|| format!("non-UTF-8 script path: {}", script.display()))?;
            run_step(
                root,
                "powershell",
                &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script_str],
            )?;
        }
        run_step(
            root,
            "python",
            &["-B", "-m", "unittest", "scripts/test-compile-replace-shaders.py"],
        )?;
        run_step(
            root,
            "python",
            &[
                "-B",
                "-m",
                "unittest",
                "discover",
                "-s",
                "scripts/capture",
                "-p",
                "test_*.py",
            ],
        )?;
    }
    Ok(())
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the workspace")
        .into()
}
