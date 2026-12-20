//! Running a workflow by hand: the `workflow_dispatch` trigger of a workflow file
//! with its inputs ([`DispatchTrigger::parse`]), the file itself ([`Client::workflow_file`]) and the dispatch
//! as a queued write ([`WorkflowDispatch`]).
//!
//! Sources, read 2026-12-06: "Workflow syntax for GitHub Actions" (`on.workflow_dispatch`,
//! `on.workflow_dispatch.inputs`, `…inputs.<input_id>.type`: `boolean`, `choice`, `number`,
//! `environment` or `string`) and "Create a workflow dispatch event" in GitHub's `OpenAPI`
//! description for API version 2026-03-10 (body `ref`, required, and `inputs`, an object of at
//! most 25 properties; defaults from the file apply to inputs left out; the answer is 200
//! with `workflow_run_id`, `run_url` and `html_url`). The 2022-11-28 version, which
//! Enterprise Server speaks, answers 204 with nothing unless asked with `return_run_details`,
//! which this client never sends: [`DispatchedRun::from_answer`] reads the id when there is
//! one.
//!
//! # Reading the file
//!
//! A workflow file is YAML of any shape, and only its `on:` key matters here.
//! [`DispatchTrigger::parse`] cuts
//! that top-level block out by indentation, and inside a mapping-form `on:` cuts the
//! `workflow_dispatch:` entry out the same way, so the rest of the file (and the other
//! triggers) may use any YAML. What is left goes through the small reader the issue forms
//! use (`issue_templates::yaml`). A trigger written in YAML that reader refuses (flow
//! mappings, anchors, tags) is [`DispatchTrigger::Unreadable`]: the app then offers GitHub's
//! own form, never a guess. An empty flow mapping as a whole value (`workflow_dispatch: {}`,
//! `inputs: {}`) is read as empty.
//!
//! Input values are sent as strings, as GitHub's own form sends them: `"true"`/`"false"`
//! for a boolean, the digits for a number, the option or environment name otherwise.

use std::collections::BTreeMap;

use http::Method;
use http::header::ACCEPT;
use serde::Deserialize;

use crate::Client;
use crate::client::WriteRequest;
use crate::error::ApiError;
use crate::issue_templates::yaml::{self, Node};
use crate::repos::RepoRef;

/// The trigger's name in a workflow file.
const TRIGGER: &str = "workflow_dispatch";

/// Workflow files larger than this are not read (GitHub's own are a few kilobytes; a
/// megabyte is far beyond any real one).
pub const MAX_WORKFLOW_FILE_BYTES: u64 = 1024 * 1024;

const WORKFLOW_FILE_ROUTE: &str = "GET /repos/{owner}/{repo}/contents/{path}";

/// The raw media type of the contents endpoint: the file's bytes instead of base64 JSON.
const RAW: &str = "application/vnd.github.raw+json";

/// What a workflow file says about running it by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchTrigger {
    /// The file has no `workflow_dispatch` trigger: it cannot be run by hand.
    Absent,
    /// It can be run by hand, with these inputs in the file's order (often none).
    Inputs(Vec<WorkflowInput>),
    /// It has the trigger, written in YAML this reader does not take. `reason` names the
    /// line and the construct, for the log and the details view.
    Unreadable {
        /// What could not be read.
        reason: String,
    },
}

/// One input of a `workflow_dispatch` trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowInput {
    /// The input's id: the key under `inputs`, and the key it is sent under.
    pub name: String,
    /// Its `description`, shown as the control's label.
    pub description: Option<String>,
    /// Whether a value must be given before the workflow can run.
    pub required: bool,
    /// Its `default`, as written.
    pub default: Option<String>,
    /// What kind of value it takes.
    pub kind: InputKind,
}

/// The `type` of an input. A missing or unknown type is text, as GitHub treats it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputKind {
    /// `string`: free text.
    Text,
    /// `boolean`: sent as `true` or `false`.
    Boolean,
    /// `choice`: one of `options`, in the file's order.
    Choice(Vec<String>),
    /// `number`: digits, sent as typed.
    Number,
    /// `environment`: the name of one of the repository's environments.
    Environment,
}

impl WorkflowInput {
    /// The value a form starts with: the default, else `false` for a boolean, the first
    /// option for a choice, and nothing otherwise.
    pub fn initial(&self) -> String {
        match (&self.default, &self.kind) {
            (Some(default), InputKind::Boolean) => is_true(default).to_string(),
            (Some(default), InputKind::Choice(options)) if options.contains(default) => {
                default.clone()
            }
            (_, InputKind::Choice(options)) => options.first().cloned().unwrap_or_default(),
            (Some(default), _) => default.clone(),
            (None, InputKind::Boolean) => false.to_string(),
            (None, _) => String::new(),
        }
    }

    /// Why `value` cannot be sent for this input, in a few words; `None` when it can.
    pub fn problem(&self, value: &str) -> Option<&'static str> {
        let value = value.trim();
        match &self.kind {
            _ if value.is_empty() && self.required => Some("Required"),
            // `NaN` and `inf` parse as floats but are no number a workflow can use.
            InputKind::Number
                if !value.is_empty() && !value.parse::<f64>().is_ok_and(f64::is_finite) =>
            {
                Some("Not a number")
            }
            _ => None,
        }
    }
}

/// YAML's `true` as GitHub reads a boolean default.
fn is_true(text: &str) -> bool {
    matches!(text.trim(), "true" | "True" | "TRUE")
}

impl DispatchTrigger {
    /// Reads the `workflow_dispatch` trigger of a workflow file (module docs, "Reading the
    /// file"). Never fails: a file that cannot be read is [`DispatchTrigger::Unreadable`] when it
    /// names the trigger and [`DispatchTrigger::Absent`] when it has no `on:` at all.
    pub fn parse(text: &str) -> DispatchTrigger {
        let lines: Vec<&str> = text.lines().collect();
        let Some(on) = cut_block(&lines, 0, "on") else {
            return DispatchTrigger::Absent;
        };
        let Some(first_child) = on.children.iter().find(|line| !is_blank_or_comment(line)) else {
            // `on: push`, `on: [push, workflow_dispatch]`.
            return match read(&[on.head]) {
                Ok(node) => inline_trigger(node.get("on")),
                Err(reason) if on.head.contains(TRIGGER) => DispatchTrigger::Unreadable { reason },
                Err(_) => DispatchTrigger::Absent,
            };
        };
        if first_child.trim_start().starts_with('-') {
            // A block sequence of event names.
            let mut block = vec![on.head];
            block.extend(on.children.iter().copied());
            return match read(&block) {
                Ok(node) => inline_trigger(node.get("on")),
                Err(reason) if block.iter().any(|line| line.contains(TRIGGER)) => {
                    DispatchTrigger::Unreadable { reason }
                }
                Err(_) => DispatchTrigger::Absent,
            };
        }
        // A mapping of events: only the `workflow_dispatch` entry is read.
        let indent = indent_of(first_child);
        let Some(trigger) = cut_block(&on.children, indent, TRIGGER) else {
            return DispatchTrigger::Absent;
        };
        let mut block = vec![trigger.head];
        block.extend(trigger.children.iter().copied());
        match read(&block) {
            Ok(node) => match node.get(TRIGGER) {
                Some(value) => inputs_of(value),
                None => DispatchTrigger::Absent,
            },
            Err(reason) => DispatchTrigger::Unreadable { reason },
        }
    }
}

/// A key's line and the more indented lines under it.
struct Block<'a> {
    head: &'a str,
    children: Vec<&'a str>,
}

/// The block of `key` among `lines`, where keys sit at `indent` columns: the key's own line
/// and every following line that is blank, a comment or indented deeper. The key may be
/// quoted (`"on":`).
fn cut_block<'a>(lines: &[&'a str], indent: usize, key: &str) -> Option<Block<'a>> {
    let start = lines.iter().position(|line| {
        indent_of(line) == indent && !is_blank_or_comment(line) && key_of(line) == Some(key)
    })?;
    let head = lines.get(start).copied()?;
    let children = lines
        .iter()
        .skip(start + 1)
        .take_while(|line| is_blank_or_comment(line) || indent_of(line) > indent)
        .copied()
        .collect();
    Some(Block { head, children })
}

/// The key of a `key: value` line, unquoted; `None` for a line that is not one.
fn key_of(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let (key, rest) = line.split_once(':')?;
    // `key:value` without a space is a plain scalar, not a mapping entry.
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let key = key.trim_end();
    let unquoted = key
        .strip_prefix('"')
        .and_then(|key| key.strip_suffix('"'))
        .or_else(|| {
            key.strip_prefix('\'')
                .and_then(|key| key.strip_suffix('\''))
        });
    Some(unquoted.unwrap_or(key))
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_blank_or_comment(line: &str) -> bool {
    let line = line.trim_start();
    line.is_empty() || line.starts_with('#')
}

/// Parses `lines` as one YAML document, reading a whole-value `{}` as empty. The error is
/// the reader's own words.
fn read(lines: &[&str]) -> Result<Node, String> {
    let text: Vec<String> = lines.iter().map(|line| without_empty_map(line)).collect();
    yaml::parse(&text.join("\n")).map_err(|error| error.to_string())
}

/// `line` with a trailing `{}` value removed (`inputs: {}` is `inputs:`), comments kept out
/// of the way. Anything else is returned as written.
fn without_empty_map(line: &str) -> String {
    let code = match line.find(" #") {
        Some(comment) => line.get(..comment).unwrap_or(line),
        None => line,
    };
    let trimmed = code.trim_end();
    match trimmed.strip_suffix("{}") {
        Some(before) if before.trim_end().ends_with(':') => before.trim_end().to_owned(),
        _ => line.to_owned(),
    }
}

/// The trigger named in a scalar or a sequence of event names: it never has inputs there.
fn inline_trigger(on: Option<&Node>) -> DispatchTrigger {
    let named = match on {
        Some(Node::Scalar(event)) => event.trim() == TRIGGER,
        Some(Node::Seq(events)) => events
            .iter()
            .any(|event| event.as_str().map(str::trim) == Some(TRIGGER)),
        _ => false,
    };
    if named {
        DispatchTrigger::Inputs(Vec::new())
    } else {
        DispatchTrigger::Absent
    }
}

/// The inputs under a `workflow_dispatch:` value.
fn inputs_of(trigger: &Node) -> DispatchTrigger {
    let inputs = match trigger.get("inputs") {
        None | Some(Node::Null) => return DispatchTrigger::Inputs(Vec::new()),
        Some(Node::Map(inputs)) => inputs,
        Some(_) => {
            return DispatchTrigger::Unreadable {
                reason: "`inputs` is not a mapping".to_owned(),
            };
        }
    };
    DispatchTrigger::Inputs(
        inputs
            .iter()
            .map(|(name, spec)| {
                let text = |key: &str| {
                    spec.get(key)
                        .and_then(Node::as_str)
                        .map(str::to_owned)
                        .filter(|value| !value.is_empty())
                };
                let options: Vec<String> = match spec.get("options") {
                    Some(Node::Seq(options)) => options
                        .iter()
                        .filter_map(Node::as_str)
                        .map(str::to_owned)
                        .collect(),
                    _ => Vec::new(),
                };
                let kind = match text("type").as_deref() {
                    Some("boolean") => InputKind::Boolean,
                    Some("number") => InputKind::Number,
                    Some("environment") => InputKind::Environment,
                    // A choice without options has nothing to choose: text, so a value can
                    // still be given.
                    Some("choice") if !options.is_empty() => InputKind::Choice(options),
                    _ => InputKind::Text,
                };
                WorkflowInput {
                    name: name.clone(),
                    description: text("description"),
                    required: text("required").is_some_and(|required| is_true(&required)),
                    // An empty default is a default too (`default: ''`), but says nothing.
                    default: text("default"),
                    kind,
                }
            })
            .collect(),
    )
}

/// A dispatch of one workflow: `POST …/actions/workflows/{id}/dispatches` as a
/// [`WriteRequest`] for the write queue, which sends it exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowDispatch {
    /// The workflow to run.
    pub workflow_id: u64,
    /// The branch or tag whose copy of the workflow file runs (`ref`).
    pub git_ref: String,
    /// The inputs by id. Empty means the body carries no `inputs` and the file's defaults
    /// apply.
    pub inputs: BTreeMap<String, String>,
}

impl WorkflowDispatch {
    /// What the write does, in plain words, for the list of pending writes.
    pub const LABEL: &'static str = "Run workflow";

    /// A dispatch of `workflow_id` at `git_ref` with the `values` of `inputs` (same order).
    /// Text is sent as typed, even empty; an empty number or environment is left out, so the
    /// file's default applies instead of a value GitHub would refuse.
    pub fn new(
        workflow_id: u64,
        git_ref: impl Into<String>,
        inputs: &[WorkflowInput],
        values: &[String],
    ) -> WorkflowDispatch {
        let inputs = inputs
            .iter()
            .zip(values)
            .filter_map(|(input, value)| {
                let value = match input.kind {
                    InputKind::Text => value.clone(),
                    InputKind::Boolean => is_true(value).to_string(),
                    InputKind::Choice(_) | InputKind::Number | InputKind::Environment => {
                        value.trim().to_owned()
                    }
                };
                let leave_out = value.is_empty() && !matches!(input.kind, InputKind::Text);
                (!leave_out).then(|| (input.name.clone(), value))
            })
            .collect();
        WorkflowDispatch {
            workflow_id,
            git_ref: git_ref.into(),
            inputs,
        }
    }

    /// The request for `repo`.
    pub fn request(&self, repo: &RepoRef) -> WriteRequest {
        let mut body = serde_json::json!({ "ref": self.git_ref });
        if !self.inputs.is_empty()
            && let Some(object) = body.as_object_mut()
        {
            object.insert("inputs".to_owned(), serde_json::json!(self.inputs));
        }
        let workflow = self.workflow_id.to_string();
        WriteRequest::post(
            &[
                "repos",
                &repo.owner,
                &repo.name,
                "actions",
                "workflows",
                &workflow,
                "dispatches",
            ],
            Some(body),
        )
    }
}

/// The run a dispatch started, when GitHub named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchedRun {
    /// The new run's id.
    pub run_id: u64,
    /// Its page on GitHub.
    pub html_url: String,
}

impl DispatchedRun {
    /// The run named in a dispatch's answer: the 200 body of API version 2026-03-10. `None`
    /// for an empty 204 (older versions): the run then shows up in the runs list.
    pub fn from_answer(body: &[u8]) -> Option<DispatchedRun> {
        #[derive(Deserialize)]
        struct Wire {
            workflow_run_id: u64,
            html_url: String,
        }
        let wire: Wire = serde_json::from_slice(body).ok()?;
        Some(DispatchedRun {
            run_id: wire.workflow_run_id,
            html_url: wire.html_url,
        })
    }
}

impl Client {
    /// The text of the workflow file at `path` (`.github/workflows/ci.yml`) on `repo`'s
    /// default branch, through the contents API's raw media type: one request.
    /// [`ApiError::NotFound`] when the default branch has no such file (a workflow that only
    /// exists on another branch).
    ///
    /// A path no git tree can hold (an empty, `.` or `..` segment) is
    /// [`ApiError::NotFound`] without a request, as for [`Client::file_at`]: the URL builder
    /// drops such segments, so `a/../b` would silently read `b`.
    #[tracing::instrument(skip_all)]
    pub async fn workflow_file(&self, repo: &RepoRef, path: &str) -> Result<String, ApiError> {
        if path
            .split('/')
            .any(|segment| matches!(segment, "" | "." | ".."))
        {
            return Err(ApiError::NotFound);
        }
        let mut segments = vec!["repos", repo.owner.as_str(), repo.name.as_str(), "contents"];
        segments.extend(path.split('/'));
        let request = self
            .request(Method::GET, self.rest_url(&segments), WORKFLOW_FILE_ROUTE)?
            .header(ACCEPT, http::HeaderValue::from_static(RAW))
            .max_bytes(MAX_WORKFLOW_FILE_BYTES);
        let response = self.send_ok(request).await?;
        Ok(String::from_utf8_lossy(&response.body).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, kind: InputKind) -> WorkflowInput {
        WorkflowInput {
            name: name.to_owned(),
            description: None,
            required: false,
            default: None,
            kind,
        }
    }

    #[test]
    fn keys_are_read_plain_and_quoted_and_only_as_mapping_entries() {
        assert_eq!(key_of("on:"), Some("on"));
        assert_eq!(key_of("\"on\": push"), Some("on"));
        assert_eq!(key_of("  'workflow_dispatch':"), Some("workflow_dispatch"));
        assert_eq!(key_of("on:push"), None, "a plain scalar, not a key");
        assert_eq!(key_of("- push"), None);
    }

    #[test]
    fn an_empty_flow_mapping_as_a_whole_value_reads_as_empty() {
        assert_eq!(
            without_empty_map("  workflow_dispatch: {}"),
            "  workflow_dispatch:"
        );
        assert_eq!(without_empty_map("  inputs: {}  # none yet"), "  inputs:");
        assert_eq!(
            without_empty_map("  push: { branches: [main] }"),
            "  push: { branches: [main] }",
            "a flow mapping with content is left for the reader to refuse"
        );
        assert_eq!(without_empty_map("  default: '{}'"), "  default: '{}'");
    }

    #[test]
    fn a_form_starts_on_the_default_or_the_kinds_own_start() {
        let with = |kind, default: Option<&str>| WorkflowInput {
            default: default.map(str::to_owned),
            ..input("x", kind)
        };
        assert_eq!(with(InputKind::Text, Some("v1")).initial(), "v1");
        assert_eq!(with(InputKind::Text, None).initial(), "");
        assert_eq!(with(InputKind::Boolean, None).initial(), "false");
        assert_eq!(with(InputKind::Boolean, Some("true")).initial(), "true");
        assert_eq!(with(InputKind::Boolean, Some("yes")).initial(), "false");
        let choice = || InputKind::Choice(vec!["debug".to_owned(), "info".to_owned()]);
        assert_eq!(with(choice(), None).initial(), "debug");
        assert_eq!(with(choice(), Some("info")).initial(), "info");
        assert_eq!(
            with(choice(), Some("trace")).initial(),
            "debug",
            "a default that is not an option cannot be chosen"
        );
    }

    #[test]
    fn required_and_numbers_are_checked_before_sending() {
        let required = WorkflowInput {
            required: true,
            ..input("tag", InputKind::Text)
        };
        assert_eq!(required.problem("  "), Some("Required"));
        assert_eq!(required.problem("v1"), None);
        let number = input("count", InputKind::Number);
        assert_eq!(
            number.problem(""),
            None,
            "an optional number may stay empty"
        );
        assert_eq!(number.problem("3"), None);
        assert_eq!(number.problem("2.5"), None);
        assert_eq!(number.problem("three"), Some("Not a number"));
    }

    #[test]
    fn a_dispatch_sends_strings_and_leaves_empty_typed_inputs_out() {
        let inputs = [
            input("message", InputKind::Text),
            input("dry_run", InputKind::Boolean),
            input("count", InputKind::Number),
            input("level", InputKind::Choice(vec!["debug".to_owned()])),
            input("target", InputKind::Environment),
        ];
        let values = ["", "true", "", "debug", " staging "].map(str::to_owned);
        let dispatch = WorkflowDispatch::new(7, "main", &inputs, &values);
        let sent: Vec<(&str, &str)> = dispatch
            .inputs
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            sent,
            [
                ("dry_run", "true"),
                ("level", "debug"),
                ("message", ""),
                ("target", "staging"),
            ]
        );
    }

    #[test]
    fn the_new_run_is_read_from_a_200_and_absent_from_a_204() {
        let body = br#"{"workflow_run_id": 1, "run_url": "https://api.github.com/repos/octo-org/octo-repo/actions/runs/1", "html_url": "https://github.com/octo-org/octo-repo/actions/runs/1"}"#;
        assert_eq!(
            DispatchedRun::from_answer(body),
            Some(DispatchedRun {
                run_id: 1,
                html_url: "https://github.com/octo-org/octo-repo/actions/runs/1".to_owned(),
            })
        );
        assert_eq!(DispatchedRun::from_answer(b""), None);
        assert_eq!(DispatchedRun::from_answer(b"{}"), None);
    }
}
