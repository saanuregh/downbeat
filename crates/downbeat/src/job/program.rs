//! `Program`: what a `#[program]` function returns, the program to start in its place.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

/// The program a program job starts, with its arguments and environment. `Out` is the type of the
/// JSON the program writes to `JOB_OUTPUT_FILE`.
///
/// Each `.arg(…)` is exactly one argument, whatever the value contains: no shell is involved.
#[derive(Debug)]
pub struct Program<Out> {
    spec: ProgramSpec,
    output: PhantomData<fn() -> Out>,
}

/// The program, its arguments and environment, as the worker receives it. A test reads what a
/// program job would start through it; only the engine starts it.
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
    /// The program: a path, or a name looked up on the worker's `PATH`.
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

    /// An argument that came from a value but looks like an option, when options are not allowed.
    pub(crate) fn smuggled_option(&self) -> Option<&str> {
        if self.values_may_be_options {
            return None;
        }
        self.value_positions.iter().map(|index| self.args[*index].as_str()).find(|arg| arg.starts_with('-'))
    }
}

impl<Out> Program<Out> {
    /// The program to start: a path, or a name looked up on the worker's `PATH`.
    pub fn new(program: impl Into<String>) -> Self {
        Program {
            spec: ProgramSpec {
                program: program.into(),
                args: Vec::new(),
                env: BTreeMap::new(),
                pass_env: Vec::new(),
                pass_secret_env: Vec::new(),
                dir: None,
                value_positions: Vec::new(),
                values_may_be_options: false,
            },
            output: PhantomData,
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

/// What a program job's generated code turns its function's `Program` into. Not public, so a product
/// runs a program only through the engine (a program job, or `run.run_program`), which stops it,
/// limits its memory and checks its arguments.
pub fn program_spec<Out>(program: Program<Out>) -> ProgramSpec {
    program.into_spec()
}

/// The exit status a program uses to say "not ready", like `not_ready(…)`. It is sysexits'
/// `EX_TEMPFAIL`, so a program that wraps a third-party tool should map the tool's exit statuses.
pub const EXIT_NOT_READY: i32 = 75;

/// The exit status a program uses to say "nothing to do", like `skip(…)`. It is sysexits'
/// `EX_PROTOCOL`, so a program that wraps a third-party tool should map the tool's exit statuses.
pub const EXIT_SKIP: i32 = 76;

/// The variables the engine itself sets for a program job.
pub(crate) mod env_names {
    pub(crate) const RUN_ID: &str = "JOB_RUN_ID";
    pub(crate) const ATTEMPT: &str = "JOB_ATTEMPT";
    pub(crate) const DRY_RUN: &str = "JOB_DRY_RUN";
    pub(crate) const OUTPUT_FILE: &str = "JOB_OUTPUT_FILE";
    /// A dated program job's date, `YYYY-MM-DD`.
    pub(crate) const DATE: &str = "JOB_DATE";
}
