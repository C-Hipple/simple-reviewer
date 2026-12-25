//! The built-in agent harness: a tool-use loop that calls a model's API directly and runs the
//! harness's own tools, instead of driving an external agent CLI.
//!
//! - `model`: the provider-neutral interface the loop talks to.
//! - `anthropic`, `openrouter`: the providers (the Claude API, and any model on OpenRouter).
//! - `tools`: the built-in tools (read-only access to a workspace).
//!
//! A task gives the model a system prompt, a prompt and tools, plus optionally a *finish tool*
//! whose input is the task's structured result: calling it with input that passes the task's
//! validation ends the run. The conversation is only ever appended to.

pub mod anthropic;
pub mod http;
pub mod model;
pub mod openrouter;
pub mod tools;

use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::text::{head, truncate};
use model::{Message, Model, Request, StopReason, ToolCall, ToolSpec, Usage, UserPart};
use tools::Tool;

/// Extra turns the model gets to finish after a limit is reached. Other tools don't run then.
const WRAP_UP_TURNS: u32 = 2;
const MAX_TOOL_OUTPUT_CHARS: usize = 100_000;

pub struct Limits {
    /// Model turns before the model is told to finish.
    pub max_turns: u32,
    /// When the run fails, however far it got.
    pub deadline: Option<Instant>,
    /// Spend after which the model is told to finish (when the provider reports cost).
    pub max_cost_usd: Option<f64>,
}

/// The tool that ends a run with the task's result.
pub struct FinishTool<'a> {
    pub spec: ToolSpec,
    /// Checks the submitted input. An error goes back to the model to fix and resubmit.
    pub validate: &'a dyn Fn(&Value) -> Result<()>,
}

pub struct Task<'a> {
    /// Marks this task's lines in the job log, where tasks that run at once interleave.
    pub label: &'a str,
    pub system: &'a str,
    pub prompt: &'a str,
    pub tools: &'a [Box<dyn Tool>],
    pub finish: Option<FinishTool<'a>>,
    pub limits: Limits,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Finish {
    /// The model called the finish tool with input that passed validation.
    Submitted(Value),
    /// The model ended with a text answer (when there is a finish tool: even after being
    /// reminded to call it).
    Answered(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub finish: Finish,
    pub usage: Usage,
    pub turns: u32,
}

/// Run the task to completion.
pub fn run(model: &dyn Model, task: &Task) -> Result<Outcome> {
    let mut specs: Vec<ToolSpec> = task.tools.iter().map(|tool| tool.spec()).collect();
    specs.extend(task.finish.as_ref().map(|finish| finish.spec.clone()));
    let tools: Vec<(&str, &dyn Tool)> =
        specs.iter().zip(task.tools).map(|(spec, tool)| (spec.name.as_str(), tool.as_ref())).collect();
    let finish_name = task.finish.as_ref().map(|finish| finish.spec.name.as_str());
    let limits = &task.limits;

    let mut messages = vec![Message::User(vec![UserPart::Text(task.prompt.to_string())])];
    let mut usage = Usage::zero();
    let mut reminded = false;
    // Some(turns left) once a limit is reached.
    let mut wrap_up: Option<u32> = None;

    for turn in 1.. {
        if limits.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            bail!("ran out of time after {} turn(s)", turn - 1);
        }
        let request = Request { system: task.system, messages: &messages, tools: &specs, deadline: limits.deadline };
        let reply = model.complete(&request).with_context(|| format!("turn {turn}"))?;
        usage.add(&reply.usage);
        if let StopReason::Refusal(why) = &reply.stop {
            bail!("{} declined to continue ({why})", model.name());
        }
        // A turn with nothing in it can't be sent back; leaving it out loses nothing.
        if !(reply.text.trim().is_empty() && reply.tool_calls.is_empty()) {
            messages.push(Message::Assistant(reply.message));
        }
        let done = |finish| Ok(Outcome { finish, usage, turns: turn });

        if reply.tool_calls.is_empty() {
            let Some(name) = finish_name.filter(|_| !reminded && wrap_up.is_none()) else {
                return done(Finish::Answered(reply.text));
            };
            reminded = true;
            let cut_off =
                if reply.stop == StopReason::MaxTokens { "Your reply was cut off at the output limit. " } else { "" };
            let reminder = format!("{cut_off}Submit your result by calling the `{name}` tool now.");
            messages.push(Message::User(vec![UserPart::Text(reminder)]));
            continue;
        }

        let mut results = Vec::new();
        for call in &reply.tool_calls {
            log_call(task.label, turn, call, finish_name);
            let (content, is_error) = match (&task.finish, &call.input) {
                (Some(finish), input) if finish.spec.name == call.name => match input {
                    Ok(input) => match (finish.validate)(input) {
                        Ok(()) => return done(Finish::Submitted(input.clone())),
                        Err(error) => {
                            (format!("Not accepted: {error:#}. Fix it and call `{}` again.", call.name), true)
                        }
                    },
                    Err(raw) => (format!("The arguments are not valid JSON: {}", head(raw, 200)), true),
                },
                _ if wrap_up.is_some() => ("Not run: the limit has been reached.".to_string(), true),
                (_, Err(raw)) => (format!("The arguments are not valid JSON: {}", head(raw, 200)), true),
                (_, Ok(input)) => match tools.iter().find(|(name, _)| *name == call.name) {
                    None => (format!("There is no tool named `{}`.", call.name), true),
                    Some((_, tool)) => match tool.call(input) {
                        Ok(output) => (output, false),
                        Err(error) => (format!("{error:#}"), true),
                    },
                },
            };
            let content = if content.trim().is_empty() { "(no output)".to_string() } else { content };
            results.push(UserPart::ToolResult {
                id: call.id.clone(),
                content: truncate(&content, MAX_TOOL_OUTPUT_CHARS),
                is_error,
            });
        }

        match wrap_up.as_mut() {
            Some(0) => bail!("{} did not finish within the limits", model.name()),
            Some(left) => *left -= 1,
            None => {
                let budget = limits.max_cost_usd.filter(|max| usage.cost_usd.is_some_and(|cost| cost >= *max));
                let limit = match budget {
                    _ if turn >= limits.max_turns => Some(format!("turn limit ({})", limits.max_turns)),
                    Some(max) => Some(format!("budget (${max:.2})")),
                    None => None,
                };
                if let Some(limit) = limit {
                    println!("  [{}] reached the {limit}; asking the model to finish", task.label);
                    wrap_up = Some(WRAP_UP_TURNS - 1);
                    let next = match finish_name {
                        Some(name) => {
                            format!("Call `{name}` now with your result, based on what you have found so far.")
                        }
                        None => "Give your final answer now.".to_string(),
                    };
                    results
                        .push(UserPart::Text(format!("You have reached the {limit}. {next} No other tools will run.")));
                }
            }
        }
        messages.push(Message::User(results));
    }
    unreachable!("the turn counter does not run out")
}

/// One line per tool call in the job log. The arguments come from untrusted input, so they are
/// shown escaped (no newlines that could start a workflow command).
fn log_call(label: &str, turn: u32, call: &ToolCall, finish_name: Option<&str>) {
    let arguments = match &call.input {
        _ if Some(call.name.as_str()) == finish_name => String::new(),
        Ok(input) => format!("{:?}", head(&input.to_string(), 160)),
        Err(raw) => format!("invalid {:?}", head(raw, 80)),
    };
    println!("  [{label}] turn {turn}: {:?} {arguments}", call.name);
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use anyhow::anyhow;
    use serde_json::json;

    use super::*;
    use model::Reply;

    /// Replies from a script, and records every request it gets.
    struct Scripted {
        replies: RefCell<Vec<Reply>>,
        requests: RefCell<Vec<Vec<Message>>>,
    }

    impl Scripted {
        fn new(replies: Vec<Reply>) -> Self {
            Self { replies: RefCell::new(replies.into_iter().rev().collect()), requests: RefCell::default() }
        }

        /// The last user turn of the `n`th request.
        fn last_user_turn(&self, n: usize) -> Vec<UserPart> {
            match self.requests.borrow()[n].last() {
                Some(Message::User(parts)) => parts.clone(),
                other => panic!("expected a user turn, got {other:?}"),
            }
        }
    }

    impl Model for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }

        fn complete(&self, request: &Request) -> Result<Reply> {
            self.requests.borrow_mut().push(request.messages.to_vec());
            self.replies.borrow_mut().pop().ok_or_else(|| anyhow!("no more replies"))
        }
    }

    fn calls(calls: &[(&str, Value)]) -> Reply {
        let tool_calls: Vec<ToolCall> = calls
            .iter()
            .enumerate()
            .map(|(i, (name, input))| ToolCall {
                id: format!("c{i}"),
                name: name.to_string(),
                input: Ok(input.clone()),
            })
            .collect();
        Reply {
            message: json!(format!("calls {calls:?}")),
            text: String::new(),
            tool_calls,
            stop: StopReason::ToolUse,
            usage: Usage { output_tokens: 1, cost_usd: Some(1.0), ..Usage::default() },
        }
    }

    fn text(text: &str) -> Reply {
        Reply {
            message: json!(text),
            text: text.into(),
            tool_calls: vec![],
            stop: StopReason::EndTurn,
            usage: Usage::zero(),
        }
    }

    struct Echo;

    impl Tool for Echo {
        fn spec(&self) -> ToolSpec {
            ToolSpec { name: "Echo".into(), description: "echo".into(), input_schema: json!({}) }
        }

        fn call(&self, input: &Value) -> Result<String> {
            match input["say"].as_str() {
                Some(text) => Ok(format!("echo: {text}")),
                None => bail!("nothing to say"),
            }
        }
    }

    fn positive(input: &Value) -> Result<()> {
        if input["n"].as_i64().is_some_and(|n| n > 0) { Ok(()) } else { bail!("n must be positive") }
    }

    fn task<'a>(tools: &'a [Box<dyn Tool>], max_turns: u32, max_cost_usd: Option<f64>) -> Task<'a> {
        Task {
            label: "test",
            system: "system",
            prompt: "do it",
            tools,
            finish: Some(FinishTool {
                spec: ToolSpec { name: "submit".into(), description: "submit".into(), input_schema: json!({}) },
                validate: &positive,
            }),
            limits: Limits { max_turns, deadline: None, max_cost_usd },
        }
    }

    fn tool_result(content: &str, is_error: bool) -> UserPart {
        UserPart::ToolResult { id: "c0".into(), content: content.into(), is_error }
    }

    #[test]
    fn runs_tools_until_the_result_is_submitted() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Echo)];
        let model = Scripted::new(vec![
            calls(&[("Echo", json!({"say": "hi"})), ("Echo", json!({}))]),
            calls(&[("Missing", json!({}))]),
            calls(&[("submit", json!({"n": 3}))]),
        ]);
        let outcome = run(&model, &task(&tools, 10, None)).unwrap();
        assert_eq!(outcome.finish, Finish::Submitted(json!({"n": 3})));
        assert_eq!((outcome.turns, outcome.usage.output_tokens, outcome.usage.cost_usd), (3, 3, Some(3.0)));
        assert_eq!(
            model.last_user_turn(1),
            [
                tool_result("echo: hi", false),
                UserPart::ToolResult { id: "c1".into(), content: "nothing to say".into(), is_error: true }
            ]
        );
        assert_eq!(model.last_user_turn(2), [tool_result("There is no tool named `Missing`.", true)]);
        // Append-only: each request starts with the one before it.
        let requests = model.requests.borrow();
        assert!(requests[2].starts_with(&requests[1]) && requests[1].starts_with(&requests[0]));
    }

    #[test]
    fn sends_a_rejected_submission_back_to_be_fixed() {
        let model = Scripted::new(vec![calls(&[("submit", json!({"n": 0}))]), calls(&[("submit", json!({"n": 1}))])]);
        let outcome = run(&model, &task(&[], 10, None)).unwrap();
        assert_eq!(outcome.finish, Finish::Submitted(json!({"n": 1})));
        assert_eq!(
            model.last_user_turn(1),
            [tool_result("Not accepted: n must be positive. Fix it and call `submit` again.", true)]
        );
    }

    #[test]
    fn reminds_a_model_that_answers_in_text_once() {
        let model = Scripted::new(vec![text("Looks fine."), calls(&[("submit", json!({"n": 1}))])]);
        assert_eq!(run(&model, &task(&[], 10, None)).unwrap().finish, Finish::Submitted(json!({"n": 1})));
        assert_eq!(
            model.last_user_turn(1),
            [UserPart::Text("Submit your result by calling the `submit` tool now.".into())]
        );

        let model = Scripted::new(vec![text("Looks fine."), text("Still fine.")]);
        assert_eq!(run(&model, &task(&[], 10, None)).unwrap().finish, Finish::Answered("Still fine.".into()));
    }

    #[test]
    fn asks_the_model_to_finish_at_the_turn_limit() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Echo)];
        let echo = || calls(&[("Echo", json!({"say": "hi"}))]);
        let model = Scripted::new(vec![echo(), echo(), calls(&[("submit", json!({"n": 1}))])]);
        let outcome = run(&model, &task(&tools, 1, None)).unwrap();
        assert_eq!(outcome.finish, Finish::Submitted(json!({"n": 1})));
        assert_eq!(
            model.last_user_turn(1),
            [
                tool_result("echo: hi", false),
                UserPart::Text(
                    "You have reached the turn limit (1). Call `submit` now with your result, based on what you have found so far. No other tools will run.".into()
                )
            ]
        );
        assert_eq!(model.last_user_turn(2), [tool_result("Not run: the limit has been reached.", true)]);

        let model = Scripted::new(vec![echo(), echo(), echo(), echo()]);
        let error = run(&model, &task(&tools, 1, None)).unwrap_err();
        assert_eq!(error.to_string(), "scripted did not finish within the limits");
        assert_eq!(model.requests.borrow().len(), 3, "two wrap-up turns after the limit");
    }

    #[test]
    fn asks_the_model_to_finish_over_budget() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Echo)];
        let model =
            Scripted::new(vec![calls(&[("Echo", json!({"say": "hi"}))]), calls(&[("submit", json!({"n": 1}))])]);
        run(&model, &task(&tools, 10, Some(0.5))).unwrap();
        let UserPart::Text(text) = &model.last_user_turn(1)[1] else { panic!() };
        assert!(text.starts_with("You have reached the budget ($0.50)."), "{text}");
    }

    #[test]
    fn fails_on_a_refusal() {
        let refusal = Reply { stop: StopReason::Refusal("refusal, category cyber".into()), ..text("") };
        let error = run(&Scripted::new(vec![refusal]), &task(&[], 10, None)).unwrap_err();
        assert_eq!(error.to_string(), "scripted declined to continue (refusal, category cyber)");
    }

    #[test]
    fn answers_in_text_without_a_finish_tool() {
        let model = Scripted::new(vec![text("42")]);
        let task = Task { finish: None, ..task(&[], 10, None) };
        assert_eq!(run(&model, &task).unwrap().finish, Finish::Answered("42".into()));
    }
}
