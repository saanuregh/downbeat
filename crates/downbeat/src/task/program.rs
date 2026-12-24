//! `Program`: a program a task runs as one of its steps, with `run.run_program(…)`.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::{Path, PathBuf};

/// A program a task runs with [`Run::run_program`](crate::Run::run_program), with its arguments,
/// environment and standard input. A program reports only its exit status.
///
/// Each `.arg(…)` is exactly one argument, whatever the value contains: no shell is involved.
#[derive(Debug)]
pub struct Program {
    spec: ProgramSpec,
}

/// The program, its arguments, environment and standard input, as the engine starts it. A test reads
/// what a task's step would start through it, from
/// [`TestRun::programs`](crate::testing::TestRun::programs); only the engine starts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramSpec {
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
    /// Variables set to these values.
    pub(crate) env: BTreeMap<String, String>,
    /// Variables copied from the worker's environment, when set there.
    pub(crate) pass_env: Vec<String>,
    /// The same, for variables whose values downbeat hides in the program's standard output and
    /// standard error.
    pub(crate) pass_secret_env: Vec<String>,
    pub(crate) dir: Option<PathBuf>,
    /// What `.stdin(…)` gave, written to the program's standard input.
    stdin: Option<String>,
    /// `.stdin(…)` was given more than once, which the run refuses before the program starts.
    pub(crate) stdin_given_twice: bool,
    /// Positions in `args` of the arguments that came from values, through `.arg(…)`.
    value_positions: Vec<usize>,
    /// `.values_may_be_options()`: an argument that came from a value may begin with `-`.
    values_may_be_options: bool,
}

/// The variables every program of the definition gets: `Definition::pass_env` and
/// `Definition::pass_secret_env`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProgramEnv {
    pub(crate) pass: Vec<String>,
    pub(crate) secret: Vec<String>,
}

impl ProgramSpec {
    /// The program: a full path, or a name resolved on `PATH` when `PATH` is passed via
    /// `.pass_env(["PATH"])` or `.env("PATH", …)`.
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Its arguments, fixed and from values, in order.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// The variables set to values with `.env(…)`.
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// The variables copied from the worker's environment with `.pass_env(…)`.
    pub fn pass_env(&self) -> &[String] {
        &self.pass_env
    }

    /// The secret variables copied from the worker's environment with `.pass_secret_env(…)`.
    pub fn pass_secret_env(&self) -> &[String] {
        &self.pass_secret_env
    }

    /// The working directory, when `.dir(…)` sets one.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// What `.stdin(…)` gave; empty when none was given.
    pub fn stdin(&self) -> &str {
        self.stdin.as_deref().unwrap_or_default()
    }

    /// Takes the owned `.stdin(…)` text without cloning, leaving empty text behind.
    pub(crate) fn take_stdin(&mut self) -> String {
        self.stdin.take().unwrap_or_default()
    }

    /// An argument that came from a value but looks like an option, when options are not allowed.
    pub(crate) fn smuggled_option(&self) -> Option<&str> {
        if self.values_may_be_options {
            return None;
        }
        self.value_positions.iter().map(|index| self.args[*index].as_str()).find(|arg| arg.starts_with('-'))
    }
}

impl Program {
    /// The program to start: a full path, or a name resolved on `PATH` when `PATH` is passed via
    /// `.pass_env(["PATH"])` or `.env("PATH", …)`.
    pub fn new(program: impl Into<String>) -> Self {
        Program {
            spec: ProgramSpec {
                program: program.into(),
                args: Vec::new(),
                env: BTreeMap::new(),
                pass_env: Vec::new(),
                pass_secret_env: Vec::new(),
                dir: None,
                stdin: None,
                stdin_given_twice: false,
                value_positions: Vec::new(),
                values_may_be_options: false,
            },
        }
    }

    /// Fixed arguments, written in the code as literals. A value built at run time goes through
    /// [`arg`](Self::arg), which keeps it from being read as an option.
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = &'static str>) -> Self {
        self.spec.args.extend(args.into_iter().map(str::to_owned));
        self
    }

    /// One argument, from a value. It stays one argument whatever it contains.
    #[must_use]
    pub fn arg(mut self, value: impl Display) -> Self {
        self.spec.value_positions.push(self.spec.args.len());
        self.spec.args.push(value.to_string());
        self
    }

    /// Set a variable in the program's environment.
    #[must_use]
    pub fn env(mut self, name: impl Into<String>, value: impl Display) -> Self {
        self.spec.env.insert(name.into(), value.to_string());
        self
    }

    /// Copy these variables from the worker's environment. No others are inherited.
    #[must_use]
    pub fn pass_env<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.spec.pass_env.extend(names.into_iter().map(Into::into));
        self
    }

    /// Copy these variables from the worker's environment, and hide their values wherever the
    /// program's standard output and standard error go: the worker's log and the tail kept with a
    /// failed run.
    #[must_use]
    pub fn pass_secret_env<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.spec.pass_secret_env.extend(names.into_iter().map(Into::into));
        self
    }

    /// The working directory.
    #[must_use]
    pub fn dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.spec.dir = Some(dir.into());
        self
    }

    /// Text written to the program's standard input, which is then closed. Without it the
    /// standard input is empty. Given twice, the run fails without a retry before the program
    /// starts.
    #[must_use]
    pub fn stdin(mut self, text: impl Display) -> Self {
        self.spec.stdin_given_twice |= self.spec.stdin.is_some();
        self.spec.stdin = Some(text.to_string());
        self
    }

    /// Allow arguments built from values to begin with `-`. Off by default, so a value cannot
    /// smuggle in an option.
    #[must_use]
    pub fn values_may_be_options(mut self) -> Self {
        self.spec.values_may_be_options = true;
        self
    }

    pub(crate) fn into_spec(self) -> ProgramSpec {
        self.spec
    }
}

/// The exit status a program uses to say "not ready", like `not_ready(…)`. It is sysexits'
/// `EX_TEMPFAIL`, so a program that wraps a third-party tool should map the tool's exit statuses.
pub const EXIT_NOT_READY: i32 = 75;

/// The exit status a program uses to say "nothing to do", like `skip(…)`. It is sysexits'
/// `EX_PROTOCOL`, so a program that wraps a third-party tool should map the tool's exit statuses.
pub const EXIT_SKIP: i32 = 76;

/// The variables the engine itself sets for a program.
pub(crate) mod env_names {
    pub(crate) const RUN_ID: &str = "TASK_RUN_ID";
    pub(crate) const ATTEMPT: &str = "TASK_ATTEMPT";
    pub(crate) const DRY_RUN: &str = "TASK_DRY_RUN";
    /// The date the run is for, `YYYY-MM-DD`.
    pub(crate) const DATE: &str = "TASK_DATE";
}
