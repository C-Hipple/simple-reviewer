//! simple-reviewer: the GitHub Action that reviews a pull request with Claude Code or with the
//! built-in agent harness (which calls a model's API directly), posts inline comments and a
//! summary, and fails the job on blocking findings. action.yml runs this binary with the inputs
//! as REVIEWER_* environment variables.

mod action;
mod builtin;
mod claude;
mod diff;
mod env;
mod git;
mod github;
mod harness;
mod kind;
mod process;
mod review;
mod text;

use std::process::ExitCode;

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("simple-reviewer {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match action::main() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            action::command("error", &format!("{error:#}"), &[]);
            ExitCode::FAILURE
        }
    }
}
