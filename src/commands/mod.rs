#[cfg(test)]
#[path = "../tests/command_helpers.rs"]
mod test_helpers;
#[cfg(test)]
pub(crate) use test_helpers::parallel;

pub(crate) mod cancellation;
mod system;
pub(crate) use system::{Console, ProcessRunner, SystemClock};

use std::fmt::Write as _;
use std::{
    collections::BTreeMap, ffi::OsString, fmt::Debug, path::PathBuf, sync::Arc, time::Duration,
};

use anyhow::{Context, Result, bail};

#[derive(Clone, Debug, Default)]
pub(crate) struct CommandOutput {
    pub status: i32,
    pub text: String,
}

impl CommandOutput {
    pub(crate) fn success(self) -> Result<String> {
        if self.status != 0 {
            if self.text.is_empty() {
                bail!("exit code {}", self.status);
            }
            bail!(
                "exit code {}\n{}",
                self.status,
                crate::diagnostics::errors::redact_url_credentials(self.text.trim())
            );
        }
        Ok(self.text.trim().into())
    }
}

#[derive(Debug, Default)]
pub(crate) struct StructuredOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub(crate) trait CommandRunner: Debug + Send + Sync {
    fn configure_timeouts(&self, _read: Duration, _command: Duration) {}

    fn execute_data(
        &self,
        program: &str,
        args: &[String],
        cwd: &std::path::Path,
        env: &BTreeMap<OsString, OsString>,
        input: &[u8],
    ) -> Result<StructuredOutput> {
        if !input.is_empty() {
            bail!("command adapter does not support input");
        }
        let output = self.execute(program, args, cwd, env)?;
        Ok(StructuredOutput {
            status: output.status,
            stdout: if output.status == 0 {
                output.text.as_bytes().to_vec()
            } else {
                Vec::new()
            },
            stderr: if output.status == 0 {
                Vec::new()
            } else {
                output.text.into_bytes()
            },
        })
    }

    #[cfg(test)]
    fn edit_messages(
        &self,
        program: &str,
        args: &[String],
        cwd: &std::path::Path,
        env: &BTreeMap<OsString, OsString>,
        messages: &[(String, String)],
    ) -> Result<CommandOutput>;

    fn execute(
        &self,
        program: &str,
        args: &[String],
        cwd: &std::path::Path,
        env: &BTreeMap<OsString, OsString>,
    ) -> Result<CommandOutput>;
}

pub(crate) trait Terminal: Debug + Send + Sync {
    fn output_columns(&self) -> Option<usize> {
        None
    }
    fn out(&self, text: &str);
    fn err(&self, text: &str);
    fn diagnostic(&self, text: &str) {
        self.err(text);
    }
    fn records_diagnostics(&self) -> bool {
        false
    }
    fn invocation_context(&self, _repository: &str, _commits: Option<usize>) {}
    fn confirm(&self, prompt: &str) -> bool;
    fn section(&self, _label: &str) {}
    fn stage(&self, _label: &str) {}
    fn stage_with_completion(&self, label: &str, _completed: &str) {
        self.stage(label);
    }
    fn finish(&self, _success: bool) {}
    fn outcome(&self, completed: &str) {
        self.err(&format!("{completed}\n"));
    }
    /// Transient descriptive context; interactive output may abbreviate it.
    fn detail(&self, text: &str) {
        self.out(text);
    }
    fn progress(&self, _label: &str, _done: usize, _total: usize) {}
    fn clear_progress(&self, _label: &str) {}
    fn has_progress(&self) -> bool {
        false
    }
    fn selection(
        &self,
        _commits: &[&crate::model::Commit],
        _stack_up: bool,
        _preview_limit: usize,
    ) -> bool {
        false
    }
    fn has_rich_results(&self) -> bool {
        false
    }
    fn preview_created(
        &self,
        _pr: crate::model::pull_request::PullRequestSummary,
        _stack_up: bool,
    ) {
    }
    fn results(
        &self,
        _commits: &[&crate::model::Commit],
        _repo: &crate::model::Repository,
        _stack_up: bool,
        _hyperlinks: crate::cli::hyperlinks::Mode,
        _summaries: &[crate::model::pull_request::PullRequestSummary],
        _use_icon_font: bool,
    ) -> bool {
        false
    }
    fn start_activity(&self, _label: &str, _wait: Option<Duration>) -> u64 {
        0
    }
    /// The detail is descriptive context which interactive renderers may shorten.
    fn start_activity_with_detail(&self, label: &str, detail: &str) -> u64 {
        self.start_activity(&format!("{label} {detail}"), None)
    }
    fn start_network_activity(&self, label: &str, network: Network, detail: &str) -> u64 {
        self.start_activity_with_detail(label, &format!("{} · {detail}", network.label()))
    }
    fn end_activity(&self, _id: u64) {}
    fn quota(&self, _resource: &str, _remaining: u64, _limit: u64, _reset: Duration) {}
    fn failure(&self) -> Option<String> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Network {
    Git,
    Api,
}

impl Network {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Git => "Git network",
            Self::Api => "GitHub API",
        }
    }
}

pub(crate) trait Clock: Debug + Send + Sync {
    fn sleep(&self, duration: Duration);
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now()
    }
}

#[derive(Debug)]
pub(crate) struct Activity<'a> {
    terminal: &'a dyn Terminal,
    id: u64,
}

impl Drop for Activity<'_> {
    fn drop(&mut self) {
        self.terminal.end_activity(self.id);
    }
}

#[derive(Debug)]
pub(crate) struct Progress<'a> {
    commands: &'a Commands,
    label: &'static str,
    completed: usize,
    total: usize,
}

impl Progress<'_> {
    pub(crate) fn targets(&self, numbers: impl Iterator<Item = u64>) {
        self.commands
            .progress_prs(self.label, numbers, self.completed, self.total);
    }

    pub(crate) fn advance(&mut self, count: usize) {
        self.completed += count;
        self.commands
            .terminal
            .progress(self.label, self.completed, self.total);
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        self.commands.terminal.clear_progress(self.label);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Commands {
    pub runner: Arc<dyn CommandRunner>,
    pub terminal: Arc<dyn Terminal>,
    pub cwd: PathBuf,
    pub env: BTreeMap<OsString, OsString>,
    pub verbose: bool,
    pub explain: bool,
    pub outcomes: crate::model::outcome::Outcomes,
    pub diagnostics: crate::diagnostics::Diagnostics,
}

impl Commands {
    pub(crate) fn network_activity(
        &self,
        label: &str,
        network: Network,
        detail: &str,
    ) -> Activity<'_> {
        Activity {
            terminal: self.terminal.as_ref(),
            id: self.terminal.start_network_activity(label, network, detail),
        }
    }

    fn command_activity(&self, program: &str, args: &[&str]) -> Activity<'_> {
        match (program, args.first().copied()) {
            ("git", Some("ls-remote")) => self.network_activity(
                "Checking remote branches",
                Network::Git,
                &format!(
                    "{} refs in this batch",
                    args.iter()
                        .filter(|arg| arg.starts_with("refs/heads/"))
                        .count()
                ),
            ),
            ("git", Some("push")) => self.network_activity(
                "Publishing branches",
                Network::Git,
                &format!(
                    "{} branches in this batch",
                    args.iter()
                        .filter(|arg| arg.contains(":refs/heads/") && !arg.starts_with("--"))
                        .count()
                ),
            ),
            ("git", Some("fetch")) => {
                self.network_activity("Fetching history", Network::Git, "Receiving remote objects")
            }
            _ => self.activity(&format!("{program} {}", args.first().unwrap_or(&"")), None),
        }
    }
    pub(crate) fn progress(&self, label: &'static str, total: usize) -> Progress<'_> {
        self.terminal.progress(label, 0, total);
        Progress {
            commands: self,
            label,
            completed: 0,
            total,
        }
    }
    pub(crate) fn activity(&self, label: &str, wait: Option<Duration>) -> Activity<'_> {
        Activity {
            terminal: self.terminal.as_ref(),
            id: self.terminal.start_activity(label, wait),
        }
    }

    pub(crate) fn run(&self, program: &str, args: &[&str]) -> Result<String> {
        let _activity = self.command_activity(program, args);
        if self.verbose {
            self.debug(&format!(
                "{program} {}",
                args.iter()
                    .map(|s| if s.contains(' ') {
                        format!("{s:?}")
                    } else {
                        (*s).into()
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        let args: Vec<_> = args.iter().map(|s| (*s).to_owned()).collect();
        let result = self
            .runner
            .execute(program, &args, &self.cwd, &self.env)
            .and_then(CommandOutput::success)
            .with_context(|| self.failure_context(program, &args));
        if self.verbose {
            self.debug(
                &result
                    .as_ref()
                    .map_or_else(ToString::to_string, Clone::clone),
            );
        }
        result
    }
    pub(crate) fn git_data(&self, args: &[&str], input: &[u8]) -> Result<String> {
        self.data("git", args, input)
    }
    pub(crate) fn jj_data(&self, args: &[&str]) -> Result<String> {
        self.data("jj", args, &[]).map(|s| s.trim().to_owned())
    }
    pub(crate) fn data(&self, program: &str, args: &[&str], input: &[u8]) -> Result<String> {
        let _activity = self.command_activity(program, args);
        let args: Vec<_> = args.iter().map(|s| (*s).to_owned()).collect();
        let output = self
            .runner
            .execute_data(program, &args, &self.cwd, &self.env, input)
            .with_context(|| self.failure_context(program, &args))?;
        if output.status != 0 {
            bail!(
                "{}: exit code {}\nstderr:\n{}\nstdout:\n{}",
                self.failure_context(program, &args),
                output.status,
                crate::diagnostics::errors::redact_url_credentials(&String::from_utf8_lossy(
                    &output.stderr
                )),
                crate::diagnostics::errors::redact_url_credentials(&String::from_utf8_lossy(
                    &output.stdout
                ))
            );
        }
        if self.verbose {
            self.debug(&String::from_utf8_lossy(&output.stderr));
        }
        String::from_utf8(output.stdout).with_context(|| {
            format!(
                "{}: command output is not valid UTF-8",
                self.failure_context(program, &args)
            )
        })
    }
    fn failure_context(&self, program: &str, args: &[String]) -> String {
        // Arguments can contain complete commit messages; identify the operation
        // without echoing arbitrary arguments or standard input into diagnostics.
        format!(
            "command `{program} {}` failed in {}",
            args.first().map_or("", String::as_str),
            self.cwd.display()
        )
    }
    pub(crate) fn git(&self, args: &[&str]) -> Result<String> {
        self.run("git", args)
    }
    pub(crate) fn jj(&self, args: &[&str]) -> Result<String> {
        self.run("jj", args)
    }
    pub(crate) fn out(&self, text: &str) {
        self.terminal.out(text);
    }
    pub(crate) fn detail(&self, text: &str) {
        self.terminal.detail(text);
    }
    pub(crate) fn explain(&self, text: &str) {
        if self.explain {
            self.terminal.diagnostic(&format!(
                "{}\n",
                crate::diagnostics::errors::redact_url_credentials(text)
            ));
        }
    }
    pub(crate) fn progress_prs(
        &self,
        label: &str,
        numbers: impl Iterator<Item = u64>,
        done: usize,
        total: usize,
    ) {
        let numbers = numbers
            .map(|number| format!("#{number}"))
            .collect::<Vec<_>>()
            .join(", ");
        self.terminal
            .progress(&format!("{label} {numbers}"), done, total);
    }
    pub(crate) fn warn(&self, text: &str) {
        let text = crate::diagnostics::errors::redact_url_credentials(text);
        self.terminal
            .err(&format!("\x1b[33m{}\x1b[0m\n", text.trim_end_matches('\n')));
    }
    pub(crate) fn debug(&self, text: &str) {
        if self.verbose && !text.is_empty() {
            let text = crate::diagnostics::errors::redact_url_credentials(text);
            let lines: Vec<_> = text.trim_end_matches('\n').split('\n').collect();
            let mut result = String::from("\x1b[38;5;245m");
            for (i, line) in lines.iter().enumerate() {
                let marker = if lines.len() == 1 {
                    " │ "
                } else if i == 0 {
                    " ┌ "
                } else if i + 1 == lines.len() {
                    " └ "
                } else {
                    " │ "
                };
                let _ = writeln!(result, "{marker}{line}");
            }
            result.push_str("\x1b[0m");
            self.terminal.err(&result);
        }
    }
}

pub(crate) fn parallel_cached<T: Send, R: Send>(
    items: Vec<T>,
    cached: impl Fn(&T) -> Option<R>,
    function: impl Fn(T) -> Result<R> + Sync,
) -> Result<Vec<R>> {
    enum Worker<'scope, R> {
        Ready(R),
        Pending(std::thread::ScopedJoinHandle<'scope, Result<R>>),
    }
    // Cached operations require no worker; join every scheduled operation before failure.
    const WORKERS: usize = 8;
    let mut remaining = items.into_iter();
    let mut output = Vec::new();
    loop {
        let batch: Vec<_> = remaining.by_ref().take(WORKERS).collect();
        if batch.is_empty() {
            return Ok(output);
        }
        let results = std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .into_iter()
                .map(|item| {
                    cached(&item).map_or_else(
                        || system::spawn_worker(scope, || function(item)).map(Worker::Pending),
                        |value| Ok(Worker::Ready(value)),
                    )
                })
                .collect();
            let joined: Vec<_> = handles
                .into_iter()
                .map(|h| {
                    h.and_then(|h| match h {
                        Worker::Ready(value) => Ok(value),
                        Worker::Pending(handle) => handle
                            .join()
                            .map_err(|_| anyhow::anyhow!("worker terminated unexpectedly"))
                            .and_then(|result| result),
                    })
                })
                .collect();
            joined.into_iter().collect::<Result<Vec<_>>>()
        })?;
        output.extend(results);
    }
}

/// Run independent observations concurrently and join both before returning either failure.
pub(crate) fn parallel_pair<A: Send, B: Send>(
    left: impl FnOnce() -> Result<A> + Send,
    right: impl FnOnce() -> Result<B> + Send,
) -> Result<(A, B)> {
    std::thread::scope(|scope| {
        let left = system::spawn_worker(scope, left);
        let right = system::spawn_worker(scope, right);
        let join = |worker: Result<std::thread::ScopedJoinHandle<'_, _>>| {
            worker.and_then(|worker| {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("worker terminated unexpectedly"))
                    .and_then(std::convert::identity)
            })
        };
        let left = join(left);
        let right = right.and_then(|worker| {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("worker terminated unexpectedly"))
                .and_then(std::convert::identity)
        });
        Ok((left?, right?))
    })
}
