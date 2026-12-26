//! The command line: arguments in, output and exit code out.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt::{Display, Write as _};
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::archive::{self, Kept, Lock, Stage, run_name};
use crate::clean::{Expiry, Outcome, Run, expiry, is_older, next_due, title};
use crate::discover::discover;
use crate::error::Error;
use crate::git;
use crate::measure::Sizes;
use crate::processes::Processes;
use crate::report::{self, Colour, Step, Text};
use crate::repository::{Choices, Repository, seconds};
use crate::signal::Signal;
use crate::survey::{Meter, Request, Survey, Surveyed, survey};
use crate::text::{count, quote, size};
use crate::verdict::{Item, Removal, Status};

const NAME: &str = "treebroom";
const WRONG_USAGE: u8 = 2;

const HELP: &str = "\
Examples:
  treebroom list ~/code
  treebroom clean --dry-run ~/code
  treebroom clean ~/code
  treebroom undo ~/code

Exit codes:
  0    success, whatever was found
  1    something could not be read, removed or brought back, or removing was
       declined
  2    wrong usage
  129  stopped by a hangup
  130  stopped by Ctrl-C
  143  stopped by a termination signal";

const LIST_HELP: &str = "\
Every worktree and branch has one of these states:
  done       nothing in it exists only here, and its work is merged
  forgotten  not merged, and not used for the days given by --idle
  keep       holds work that exists only here, or is in use
  unsure     looks merged, and that cannot be proven
  broken     its directory or its repository is not where git expects it

Work counts as merged when a base branch contains the commit, or has one commit
in which every file that the branch changed has the change. A matching name or
message is no proof. treebroom does not fetch: run git fetch first.

--generated lets go: dist, coverage, .turbo, .nuxt, .angular, .parcel-cache,
.pytest_cache, .terraform, *.tsbuildinfo, .eslintcache and logs. It is kept for
undo like everything else.

These settings of git are read, in a repository or for all of them:
  treebroom.base        like --base
  treebroom.keep        like --keep
  treebroom.disposable  like --disposable
  treebroom.generated   like --generated, true or false

With --json every line is one worktree or branch:
  kind               worktree or branch
  repository         directory of the repository
  path               directory of the worktree, null for a branch without one
  branch, commit     null when there is none
  status             done, forgotten, keep, unsure or broken
  reasons            why, for people
  removes_worktree   whether clean may remove the worktree. A forgotten one goes
                     only with --forgotten, a broken one only with --missing
  removes_branch     whether clean removes the branch
  bytes              space on disk, null with --no-size
  build_directories  path and bytes of what a build makes again, and whether it is
                     small and therefore kept_for_undo
  last_used          seconds since 1970, or null
A name that is not UTF-8 also has its exact bytes, as path_hex and so on.

Example:
  treebroom list ~/code";

const CLEAN_HELP: &str = "\
Removes what list calls done. A worktree whose branch is merged goes together
with the branch. Before and after each removal everything is examined once more,
and what changed is put back.

What was removed is kept in its repository. treebroom undo brings it back with
its ignored files and logs. Only directories of more than 16 MiB that a build
makes again are deleted at once: they are named in the plan. A copy that is older
than --undo-days is deleted by the first run that finds it so for a day, and is
named in the plan as well. With 0 it goes at once.

With --json every line is one item as in list, with these fields as well, or an
old copy as in empty:
  action  would_remove, removed, left or failed
  run     the name of the run, for undo
  freed   bytes that are free now. The rest follows when the undo copy goes

Examples:
  treebroom clean --dry-run ~/code
  treebroom clean --forgotten --idle 90 ~/code
  treebroom clean --generated --disposable '*.sqlite' ~/code";

const UNDO_HELP: &str = "\
Without --run the last run is undone. Build directories do not come back.

With --json every line is one item:
  action      kept, would_restore, restored or failed
  run         the name of the run
  repository  directory in which git keeps the repository
  path        directory of the worktree, null for a branch without one
  branch      null when none was removed
  bytes       space that the copy takes
  message     what went wrong, for failed

Examples:
  treebroom undo ~/code
  treebroom undo --list ~/code
  treebroom undo --run 20261224-180000 ~/code";

const EMPTY_HELP: &str = "\
What was deleted this way cannot come back.

With --yes nobody sees the list, and a clock can be wrong. Then --older-than
deletes only what an earlier run, at least a day before, also found too old.

With --json every line is one item as in undo, with the action would_delete,
deleted or failed.

Examples:
  treebroom empty --dry-run ~/code
  treebroom empty --older-than 7 ~/code";

/// Shows which git worktrees and branches are done, and removes them without losing work
#[derive(Debug, Parser)]
#[command(name = NAME, version, after_help = HELP)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show every worktree and branch, and whether it may go
    #[command(after_help = LIST_HELP)]
    List(List),
    /// Remove what is done, after showing a plan and asking
    #[command(after_help = CLEAN_HELP)]
    Clean(Clean),
    /// Bring back what was removed
    #[command(after_help = UNDO_HELP)]
    Undo(Undo),
    /// Delete for good what is kept for undo
    #[command(after_help = EMPTY_HELP)]
    Empty(Empty),
    /// Print the completion script for a shell
    Completions { shell: clap_complete::Shell },
    /// Print the manual page of the program or of one command
    Man { command: Option<Page> },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Page {
    List,
    Clean,
    Undo,
    Empty,
}

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Clean => "clean",
            Self::Undo => "undo",
            Self::Empty => "empty",
        }
    }
}

#[derive(Debug, Args)]
struct List {
    #[command(flatten)]
    selection: Selection,
    #[command(flatten)]
    output: Output,
}

#[derive(Debug, Args)]
struct Clean {
    #[command(flatten)]
    selection: Selection,
    #[command(flatten)]
    consent: Consent,
    /// Also remove clean worktrees that nobody used for long. Their branches stay
    #[arg(long)]
    forgotten: bool,
    /// Also remove what git keeps of worktrees whose directory is not there. Look
    /// first whether a disk is missing
    #[arg(long)]
    missing: bool,
    /// Delete for good what was removed more than this many days ago
    #[arg(long, value_name = "DAYS", default_value_t = 30)]
    undo_days: u64,
    #[command(flatten)]
    output: Output,
}

#[derive(Debug, Args)]
struct Undo {
    /// Directories to search for repositories
    #[arg(value_name = "PATH", default_value = ".")]
    paths: Vec<PathBuf>,
    /// The run to undo, instead of the last one
    #[arg(long, value_name = "RUN")]
    run: Option<String>,
    /// Show every run that can be undone and change nothing
    #[arg(long, conflicts_with_all = ["run", "dry_run"])]
    list: bool,
    /// Show what would come back and change nothing
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    output: Output,
}

#[derive(Debug, Args)]
struct Empty {
    /// Directories to search for repositories
    #[arg(value_name = "PATH", default_value = ".")]
    paths: Vec<PathBuf>,
    #[command(flatten)]
    consent: Consent,
    /// Only what was removed more than this many days ago
    #[arg(long, value_name = "DAYS", default_value_t = 0)]
    older_than: u64,
    #[command(flatten)]
    output: Output,
}

#[derive(Debug, Args)]
struct Consent {
    /// Show what would happen and change nothing
    #[arg(long)]
    dry_run: bool,
    /// Do not ask
    #[arg(long, short)]
    yes: bool,
}

impl Consent {
    fn can_be_had(&self) -> bool {
        self.dry_run || self.yes || (io::stdin().is_terminal() && io::stderr().is_terminal())
    }
}

#[derive(Debug, Args)]
struct Selection {
    /// Directories to search for repositories. A directory inside a repository
    /// stands for that repository
    #[arg(value_name = "PATH", default_value = ".")]
    paths: Vec<PathBuf>,
    /// The branch that finished work is merged into, instead of the default one
    /// of the remote and main, master, trunk, develop, development or dev
    #[arg(long, value_name = "BRANCH")]
    base: Vec<OsString>,
    /// Never remove branches with this name. * is a wildcard
    #[arg(long, value_name = "NAME")]
    keep: Vec<String>,
    /// Files with this name or path that git ignores may go. * is a wildcard
    #[arg(long, value_name = "NAME")]
    disposable: Vec<String>,
    /// What common tools make again may go when git ignores it, such as dist,
    /// coverage and logs. See below for all of it
    #[arg(long)]
    generated: bool,
    /// Days without use after which clean work counts as forgotten
    #[arg(long, value_name = "DAYS", default_value_t = 30)]
    idle: u64,
    /// Do not measure how much space everything takes
    #[arg(long)]
    no_size: bool,
}

#[derive(Debug, Args)]
struct Output {
    /// Write one JSON object per line
    #[arg(long)]
    json: bool,
    /// Write only errors to stderr
    #[arg(long, short)]
    quiet: bool,
    /// When to use colour
    #[arg(long, value_name = "WHEN", default_value = "auto")]
    color: When,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum When {
    Auto,
    Always,
    Never,
}

impl Output {
    fn colour(&self) -> Colour {
        let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        let is_dumb = std::env::var_os("TERM").is_some_and(|terminal| terminal == "dumb");
        let wanted = match self.color {
            When::Always => true,
            When::Never => false,
            When::Auto => io::stdout().is_terminal() && !is_set("NO_COLOR") && !is_dumb,
        };
        if wanted { Colour::Yes } else { Colour::No }
    }

    fn text<W: Write>(&self, out: W) -> Text<W> {
        Text {
            out,
            here: here(),
            colour: self.colour(),
        }
    }
}

enum Failure {
    Problem(Error),
    Output(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Problem(error)
    }
}

/// Runs the program with the arguments of the process.
pub fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => return explain(&error),
    };
    let signal = match Signal::listen() {
        Ok(signal) => signal,
        Err(error) => {
            complain(&format!("cannot listen to signals: {error}"));
            return ExitCode::FAILURE;
        }
    };
    let result = match cli.command {
        Command::List(list) => run_list(&list, &signal),
        Command::Clean(clean) => run_clean(&clean, &signal),
        Command::Undo(undo) => run_undo(&undo, &signal),
        Command::Empty(empty) => run_empty(&empty, &signal),
        Command::Completions { shell } => print(&completions(shell)),
        Command::Man { command } => manual(command).and_then(|page| print(&page)),
    };
    if let (Some(code), Err(Failure::Problem(Error::Stopped))) = (signal.exit_code(), &result) {
        return ExitCode::from(code);
    }
    match result {
        Ok(code) => code,
        Err(Failure::Problem(problem)) => {
            complain(&problem);
            ExitCode::FAILURE
        }
        Err(Failure::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        Err(Failure::Output(error)) => {
            complain(&format!("cannot write the output: {error}"));
            ExitCode::FAILURE
        }
    }
}

/// Prints help and version to stdout, and wrong usage to stderr with the usage
/// line, which the parser leaves out for some errors.
fn explain(error: &clap::Error) -> ExitCode {
    let message = error.to_string();
    if !error.use_stderr() {
        return match io::stdout().write_all(message.as_bytes()) {
            Err(error) if error.kind() != io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
            _ => ExitCode::SUCCESS,
        };
    }
    let mut stderr = io::stderr();
    _ = stderr.write_all(message.as_bytes());
    if !message.contains("Usage: ") {
        _ = writeln!(stderr, "\n{}", usage());
    }
    ExitCode::from(WRONG_USAGE)
}

/// The usage line of the command that was given, or of the program.
fn usage() -> clap::builder::StyledStr {
    let mut program = Cli::command();
    program.build();
    let name = std::env::args_os().nth(1).unwrap_or_default();
    match program.find_subcommand_mut(name) {
        Some(command) => command.render_usage(),
        None => program.render_usage(),
    }
}

/// Writes a message to stderr. There is nowhere to report a failure to do so.
fn complain(message: &impl Display) {
    _ = writeln!(io::stderr(), "{NAME}: {message}");
}

fn print(content: &[u8]) -> Result<ExitCode, Failure> {
    io::stdout().write_all(content)?;
    Ok(ExitCode::SUCCESS)
}

fn completions(shell: clap_complete::Shell) -> Vec<u8> {
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), NAME, &mut script);
    script
}

fn manual(page: Option<Page>) -> Result<Vec<u8>, Failure> {
    let mut program = Cli::command().disable_help_subcommand(true);
    program.build();
    let command = match page.and_then(|page| program.find_subcommand(page.name())) {
        Some(command) => command.clone(),
        None => program,
    };
    let mut page = Vec::new();
    clap_mangen::Man::new(command).render(&mut page)?;
    Ok(page)
}

fn look(selection: &Selection, output: &Output, signal: &Signal) -> Result<Survey, Failure> {
    git::check_version()?;
    let request = Request {
        paths: &selection.paths,
        choices: Choices {
            bases: selection.base.clone(),
            keep: selection.keep.clone(),
            disposable: selection.disposable.clone(),
            generated: selection.generated,
        },
        sizes: if selection.no_size {
            Sizes::Skipped
        } else {
            Sizes::Measured
        },
        idle_days: selection.idle,
    };
    let meter = Meter::new(!output.quiet && io::stderr().is_terminal());
    let survey = survey(&request, signal, |done, all| meter.show(done, all))?;
    drop(meter);
    for note in &survey.notes {
        complain(note);
    }
    for surveyed in &survey.repositories {
        for kept in &surveyed.kept {
            if kept.record.state == Stage::Removing {
                complain(&format!(
                    "a run was stopped halfway, bring back {} with: {}",
                    title(kept, &here()),
                    undo_command(&kept.run, [surveyed.repository.directory()])
                ));
            }
        }
    }
    for problem in &survey.problems {
        complain(problem);
    }
    Ok(survey)
}

fn here() -> PathBuf {
    std::env::current_dir().unwrap_or_default()
}

/// The command that brings a run back, for a shell in any directory.
fn undo_command<'a>(run: &str, paths: impl IntoIterator<Item = &'a Path>) -> String {
    let paths: Vec<String> = paths.into_iter().map(quote).collect();
    format!("{NAME} undo --run {run} {}", paths.join(" "))
}

/// Asks a question whose answer is no unless it is yes. A signal ends the wait.
fn confirm(question: &str, signal: &Signal) -> Result<bool, Failure> {
    const GLANCE: Duration = Duration::from_millis(50);
    let mut stderr = io::stderr();
    write!(stderr, "{question} [y/N] ")?;
    stderr.flush()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut answer = String::new();
        let read = io::stdin().read_line(&mut answer);
        // Nobody listens any more after a signal.
        _ = sender.send(read.map(|_| answer));
    });
    let answer = loop {
        match receiver.recv_timeout(GLANCE) {
            Ok(answer) => break answer?,
            Err(_) if signal.exit_code().is_some() => {
                writeln!(stderr)?;
                return Err(Error::Stopped.into());
            }
            Err(_) => {}
        }
    };
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn nobody_to_ask() -> ExitCode {
    complain(&"nobody to ask. Add --yes to go on, or --dry-run to see what would happen");
    ExitCode::from(WRONG_USAGE)
}

fn run_clean(clean: &Clean, signal: &Signal) -> Result<ExitCode, Failure> {
    if !clean.consent.can_be_had() {
        return Ok(nobody_to_ask());
    }
    let output = &clean.output;
    let survey = look(&clean.selection, output, signal)?;
    let mut code = if survey.problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    let planned = plan(clean, survey);
    let expired: u64 = planned
        .iter()
        .map(|surveyed| surveyed.kept.len() as u64)
        .sum();
    let total = Total::new(planned.iter().flat_map(|surveyed| &surveyed.items));
    if planned.is_empty() {
        if !output.quiet {
            complain(&"nothing may go. treebroom list tells why");
        }
        return Ok(code);
    }
    show_plan(clean, &planned)?;
    let mut amount = total.to_string();
    if expired > 0 {
        _ = write!(
            amount,
            ", and delete {} for good that went more than {} ago",
            count(expired, "item"),
            count(clean.undo_days, "day")
        );
    }
    if clean.consent.dry_run {
        if !output.quiet {
            complain(&format!("would remove {amount}"));
        }
        return Ok(code);
    }
    if !clean.consent.yes && !confirm(&format!("Remove {amount}?"), signal)? {
        complain(&"nothing was changed");
        return Ok(ExitCode::FAILURE);
    }
    signal.check()?;
    let name = run_name(seconds(SystemTime::now()));
    let run = Run { name: &name };
    let mut done = Done::default();
    for surveyed in &planned {
        match remove_all(&run, surveyed, output, signal, &mut done) {
            Ok(Went::Well) => {}
            Ok(Went::Badly) => code = ExitCode::FAILURE,
            Err(Failure::Output(error)) => {
                complain(&format!(
                    "stopped, because the output cannot be written: {error}"
                ));
                code = ExitCode::FAILURE;
                break;
            }
            Err(failure) => return Err(failure),
        }
    }
    if !output.quiet {
        complain(&format!(
            "removed {}, {} free now, {} once the undo copies go",
            done.total,
            size(done.freed),
            size(done.kept)
        ));
        if done.total.worktrees + done.total.branches > 0 {
            let folders = done.repositories.iter().map(PathBuf::as_path);
            complain(&format!("undo with: {}", undo_command(&name, folders)));
        }
    }
    signal.check()?;
    Ok(code)
}

/// Leaves only what goes: the items to remove, and the old copies to delete.
fn plan(clean: &Clean, survey: Survey) -> Vec<Surveyed> {
    let now = seconds(SystemTime::now());
    let goes = |item: &Item| {
        item.removal != Removal::Nothing
            && match item.status {
                Status::Forgotten => clean.forgotten,
                Status::Broken => clean.missing,
                _ => true,
            }
    };
    let mut planned = Vec::new();
    for mut surveyed in survey.repositories {
        if !clean.consent.dry_run {
            mark_due(&mut surveyed.kept, clean.undo_days, now);
        }
        surveyed.items.retain(goes);
        if surveyed.repository.has_unreadable_records {
            // Nobody knows what else a run belongs to.
            surveyed.kept.clear();
        }
        surveyed
            .kept
            .retain(|kept| expiry(kept, clean.undo_days, now) == Expiry::Over);
        if !(surveyed.items.is_empty() && surveyed.kept.is_empty()) {
            planned.push(surveyed);
        }
    }
    planned
}

/// Writes down which copies are due, so that a run after this one deletes them.
fn mark_due(all: &mut [Kept], days: u64, now: u64) -> Went {
    let mut went = Went::Well;
    for kept in all {
        let due = next_due(kept, days, now);
        if due == kept.record.due {
            continue;
        }
        let common = kept.common.clone();
        if let Err(error) = Lock::take(&common).and_then(|_lock| kept.mark_due(due)) {
            complain(&error);
            went = Went::Badly;
        }
    }
    went
}

fn show_plan(clean: &Clean, planned: &[Surveyed]) -> Result<(), Failure> {
    let output = &clean.output;
    let is_plan_shown = clean.consent.dry_run || !clean.consent.yes;
    if output.json && clean.consent.dry_run {
        for surveyed in planned {
            for item in &surveyed.items {
                let step = Step {
                    action: "would_remove",
                    run: None,
                    freed: None,
                };
                report::json(
                    &mut io::stdout().lock(),
                    Some(&step),
                    &surveyed.repository,
                    item,
                )?;
            }
            for kept in &surveyed.kept {
                show_kept(output, kept, "would_delete", None)?;
            }
        }
    } else if is_plan_shown {
        // With --json only the lines of JSON belong to the output.
        let mut text = if output.json {
            output.text(Box::new(io::stderr()) as Box<dyn Write>)
        } else {
            output.text(Box::new(io::stdout().lock()) as Box<dyn Write>)
        };
        for surveyed in planned.iter().filter(|surveyed| !surveyed.items.is_empty()) {
            text.plan(surveyed)?;
        }
        let now = seconds(SystemTime::now());
        for surveyed in planned {
            text.expired(&surveyed.kept, now)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Went {
    Well,
    Badly,
}

/// What a run did so far.
#[derive(Debug, Default)]
struct Done {
    total: Total,
    freed: u64,
    kept: u64,
    repositories: Vec<PathBuf>,
}

/// What programs do, seen again when the last look is some time ago.
struct Watch<'a> {
    places: &'a HashSet<&'a Path>,
    time: Instant,
    processes: Processes,
}

impl<'a> Watch<'a> {
    fn new(places: &'a HashSet<&'a Path>) -> Self {
        Self {
            places,
            time: Instant::now(),
            processes: if places.is_empty() {
                Processes::default()
            } else {
                Processes::look(places)
            },
        }
    }

    fn now(&mut self) -> &Processes {
        const BELIEVED: Duration = Duration::from_secs(3);
        if self.time.elapsed() > BELIEVED && !self.places.is_empty() {
            *self = Self::new(self.places);
        }
        &self.processes
    }
}

fn remove_all(
    run: &Run,
    surveyed: &Surveyed,
    output: &Output,
    signal: &Signal,
    done: &mut Done,
) -> Result<Went, Failure> {
    let repository = &surveyed.repository;
    let _lock = match Lock::take(&repository.common) {
        Ok(lock) => lock,
        Err(error) => {
            complain(&error);
            return Ok(Went::Badly);
        }
    };
    let mut went = Went::Well;
    for kept in &surveyed.kept {
        match kept.clone().delete() {
            Ok(()) => show_kept(output, kept, "deleted", None)?,
            Err(error) => {
                complain(&error);
                show_kept(output, kept, "failed", Some(&error.to_string()))?;
                went = Went::Badly;
            }
        }
    }
    let paths = surveyed
        .items
        .iter()
        .filter_map(|item| item.path.as_deref());
    let places: HashSet<&Path> = paths.collect();
    let mut watch = Watch::new(&places);
    for item in &surveyed.items {
        if signal.check().is_err() {
            break;
        }
        let (action, freed, reason) = match run.remove(repository, item, watch.now()) {
            Ok(Outcome::Removed { freed, kept }) => {
                done.total.add(item);
                if done.repositories.last().map(PathBuf::as_path) != Some(repository.directory()) {
                    done.repositories.push(repository.directory().to_owned());
                }
                done.freed += freed;
                done.kept += kept;
                ("removed", Some(freed), None)
            }
            Ok(Outcome::Left(reason)) => ("left", None, Some(reason)),
            Err(error) => ("failed", None, Some(error.to_string())),
        };
        let mut item = item.clone();
        if let Some(reason) = reason {
            complain(&format!(
                "{action} {}: {reason}",
                output.text(io::sink()).title(&item)
            ));
            item.reasons = vec![reason];
            went = Went::Badly;
        } else if !output.json {
            writeln!(
                io::stdout(),
                "removed {}",
                output.text(io::sink()).title(&item)
            )?;
        }
        if output.json {
            let step = Step {
                action,
                run: Some(run.name),
                freed,
            };
            report::json(&mut io::stdout().lock(), Some(&step), repository, &item)?;
        }
    }
    Ok(went)
}

/// Everything that is kept for undo in the repositories under some paths, and
/// the last run that has a record nobody can read.
fn all_kept(paths: &[PathBuf], signal: &Signal) -> Result<(Vec<Kept>, Went, String), Failure> {
    git::check_version()?;
    let discovery = discover(paths, signal)?;
    let mut all = Vec::new();
    let mut last_unreadable = String::new();
    let mut went = Went::Well;
    for problem in &discovery.problems {
        complain(problem);
        went = Went::Badly;
    }
    for common in &discovery.repositories {
        let archive = Repository::check_owner(common).and_then(|()| archive::read(common));
        match archive {
            Ok(archive) => {
                all.extend(archive.kept);
                for bad in archive.unreadable {
                    complain(&bad.error);
                    last_unreadable = last_unreadable.max(bad.run);
                    went = Went::Badly;
                }
            }
            Err(error) => {
                complain(&error);
                went = Went::Badly;
            }
        }
    }
    all.sort_by(|one, other| one.run.cmp(&other.run));
    Ok((all, went, last_unreadable))
}

fn show_kept(
    output: &Output,
    kept: &Kept,
    action: &str,
    message: Option<&str>,
) -> Result<(), Failure> {
    let mut out = io::stdout().lock();
    if output.json {
        report::json_kept(&mut out, kept, action, message)?;
    } else if message.is_none() {
        let what = title(kept, &here());
        let cost = size(kept.record.bytes);
        match action {
            "kept" => writeln!(out, "{}  {what}  {cost}", kept.run)?,
            action => writeln!(out, "{} {what}", action.replace('_', " "))?,
        }
    }
    Ok(())
}

fn run_undo(undo: &Undo, signal: &Signal) -> Result<ExitCode, Failure> {
    let output = &undo.output;
    let (mut all, mut went, last_unreadable) = all_kept(&undo.paths, signal)?;
    if undo.list {
        for kept in all
            .iter()
            .filter(|kept| kept.record.state != Stage::Deleting)
        {
            show_kept(output, kept, "kept", None)?;
        }
        if !output.quiet {
            let bytes = all.iter().map(|kept| kept.record.bytes).sum();
            let number = count(all.len() as u64, "item");
            complain(&format!("{number} of {} kept for undo", size(bytes)));
        }
        return Ok(went.into());
    }
    let last = all.last().map(|kept| kept.run.clone());
    if undo.run.is_none() && !last_unreadable.is_empty() && last <= Some(last_unreadable.clone()) {
        complain(&format!(
            "the last run is {last_unreadable}, and a record of it cannot be read. Name a run \
             with --run, treebroom undo --list shows them"
        ));
        return Ok(ExitCode::FAILURE);
    }
    let Some(run) = undo.run.clone().or(last) else {
        complain(&"nothing is kept for undo here");
        return Ok(ExitCode::FAILURE);
    };
    all.retain(|kept| kept.run == run);
    if all.is_empty() {
        complain(&format!(
            "there is no run {} here, see treebroom undo --list",
            quote(&run)
        ));
        return Ok(ExitCode::FAILURE);
    }
    let mut restored = 0;
    for kept in &all {
        signal.check()?;
        let result = if undo.dry_run {
            kept.check()
        } else {
            Lock::take(&kept.common).and_then(|_lock| kept.restore())
        };
        match result {
            Ok(()) if undo.dry_run => show_kept(output, kept, "would_restore", None)?,
            Ok(()) => {
                restored += 1;
                show_kept(output, kept, "restored", None)?;
                let worktree = kept.record.worktree.as_ref();
                let builds = worktree.map_or_default(|worktree| worktree.builds.as_slice());
                if !(builds.is_empty() || output.quiet) {
                    let names: Vec<String> =
                        builds.iter().map(|build| quote(build.path())).collect();
                    let place = title(kept, &here());
                    complain(&format!(
                        "not kept, build again in {place}: {}",
                        names.join(", ")
                    ));
                }
            }
            Err(error) => {
                complain(&format!("failed {}: {error}", title(kept, &here())));
                show_kept(output, kept, "failed", Some(&error.to_string()))?;
                went = Went::Badly;
            }
        }
    }
    if !(output.quiet || undo.dry_run) {
        complain(&format!("brought back {}", count(restored, "item")));
    }
    Ok(went.into())
}

fn run_empty(empty: &Empty, signal: &Signal) -> Result<ExitCode, Failure> {
    if !empty.consent.can_be_had() {
        return Ok(nobody_to_ask());
    }
    let output = &empty.output;
    let (mut all, mut went, _) = all_kept(&empty.paths, signal)?;
    for kept in all
        .iter()
        .filter(|kept| kept.record.state == Stage::Removing)
    {
        complain(&format!(
            "left {}, its run was stopped halfway. Bring it back with: {}",
            title(kept, &here()),
            undo_command(&kept.run, [kept.common.as_path()])
        ));
        went = Went::Badly;
    }
    let now = seconds(SystemTime::now());
    let days = empty.older_than;
    // Nobody looks at the list, and the clock can be wrong.
    let is_unseen = empty.consent.yes && days > 0;
    if is_unseen {
        if !empty.consent.dry_run && mark_due(&mut all, days, now) == Went::Badly {
            went = Went::Badly;
        }
        let due = all
            .iter()
            .filter(|kept| expiry(kept, days, now) == Expiry::Due);
        let due = due.count() as u64;
        if due > 0 && !output.quiet {
            complain(&format!(
                "{} can go when a run a day later finds the same age",
                count(due, "item")
            ));
        }
    }
    all.retain(|kept| {
        let is_over = if is_unseen {
            expiry(kept, days, now) == Expiry::Over
        } else {
            is_older(kept, days, now)
        };
        kept.record.state != Stage::Removing && is_over
    });
    let bytes = all.iter().map(|kept| kept.record.bytes).sum();
    let amount = format!("{} of {}", count(all.len() as u64, "item"), size(bytes));
    let is_plan_shown = empty.consent.dry_run || !empty.consent.yes;
    if is_plan_shown && (empty.consent.dry_run || !output.json) {
        for kept in &all {
            show_kept(output, kept, "would_delete", None)?;
        }
    }
    if empty.consent.dry_run || all.is_empty() {
        if !output.quiet {
            complain(&if all.is_empty() {
                "nothing is there to delete".to_owned()
            } else {
                format!("would delete {amount} for good")
            });
        }
        return Ok(went.into());
    }
    if !empty.consent.yes && !confirm(&format!("Delete {amount} for good?"), signal)? {
        complain(&"nothing was changed");
        return Ok(ExitCode::FAILURE);
    }
    for kept in &mut all {
        signal.check()?;
        match Lock::take(&kept.common).and_then(|_lock| kept.delete()) {
            Ok(()) => show_kept(output, kept, "deleted", None)?,
            Err(error) => {
                complain(&format!("failed {}: {error}", title(kept, &here())));
                show_kept(output, kept, "failed", Some(&error.to_string()))?;
                went = Went::Badly;
            }
        }
    }
    Ok(went.into())
}

impl From<Went> for ExitCode {
    fn from(went: Went) -> Self {
        match went {
            Went::Well => Self::SUCCESS,
            Went::Badly => Self::FAILURE,
        }
    }
}

fn run_list(list: &List, signal: &Signal) -> Result<ExitCode, Failure> {
    let survey = look(&list.selection, &list.output, signal)?;
    let broken = survey
        .orphans
        .iter()
        .map(|path| (path, "the repository it belongs to is gone".to_owned()))
        .chain(survey.copies.iter().map(|(path, original)| {
            (
                path,
                format!("a copy of {}, which git does not know", quote(original)),
            )
        }));
    let mut out = BufWriter::new(io::stdout().lock());
    if list.output.json {
        for surveyed in &survey.repositories {
            for item in &surveyed.items {
                report::json(&mut out, None, &surveyed.repository, item)?;
            }
        }
        for (path, reason) in broken {
            report::json_broken(&mut out, path, &reason)?;
        }
    } else {
        let now = seconds(SystemTime::now());
        let mut text = list.output.text(&mut out);
        for surveyed in survey
            .repositories
            .iter()
            .filter(|surveyed| !surveyed.items.is_empty())
        {
            text.repository(surveyed, now)?;
        }
        for (path, reason) in broken {
            text.broken(path, &reason)?;
        }
    }
    out.flush()?;
    if !list.output.quiet {
        complain(&summary(&survey));
    }
    Ok(if survey.problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn summary(survey: &Survey) -> String {
    let items = || {
        survey
            .repositories
            .iter()
            .flat_map(|surveyed| &surveyed.items)
    };
    let goes = |item: &&Item| !matches!(item.status, Status::Forgotten | Status::Broken);
    let total = Total::new(items().filter(goes));
    let mut text = format!(
        "{}, {} may go",
        count(survey.repositories.len() as u64, "repository"),
        total
    );
    let forgotten =
        items().filter(|item| item.status == Status::Forgotten && item.removal != Removal::Nothing);
    let forgotten = forgotten.count() as u64;
    if forgotten > 0 {
        _ = write!(text, ", {} forgotten", count(forgotten, "worktree"));
    }
    let missing =
        items().filter(|item| item.status == Status::Broken && item.removal != Removal::Nothing);
    let missing = missing.count() as u64;
    if missing > 0 {
        _ = write!(text, ", {} without a directory", count(missing, "worktree"));
    }
    let ignored = items().filter(|item| item.has_only_ignored).count() as u64;
    if ignored > 0 {
        _ = write!(
            text,
            ". Only ignored files keep {}, --generated or --disposable lets them go",
            count(ignored, "more worktree")
        );
    }
    text
}

/// What a set of removals amounts to.
#[derive(Debug, Default)]
struct Total {
    worktrees: u64,
    branches: u64,
    bytes: u64,
}

impl Total {
    fn new<'a>(items: impl Iterator<Item = &'a Item>) -> Self {
        let mut total = Self::default();
        for item in items.filter(|item| item.removal != Removal::Nothing) {
            total.add(item);
        }
        total
    }

    fn add(&mut self, item: &Item) {
        self.worktrees += u64::from(item.removal != Removal::Branch);
        self.branches += u64::from(item.removal != Removal::Worktree);
        self.bytes += item.bytes.unwrap_or_default();
    }
}

impl Display for Total {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} and {}",
            count(self.worktrees, "worktree"),
            count(self.branches, "branch")
        )?;
        if self.bytes > 0 {
            write!(formatter, " of {}", size(self.bytes))?;
        }
        Ok(())
    }
}
