//! Issue templates: Markdown templates with front matter, YAML issue forms and the
//! chooser's `config.yml`, read from a repository's `.github/ISSUE_TEMPLATE/` folder.
//!
//! [`IssueTemplates::parse`] turns the folder's files into what the create sheet offers; the
//! files come from the local clone when one is open, else from [`Client::issue_template_files`]
//! (REST contents). A form's answers become the issue body with [`render_form_body`], in the
//! Markdown GitHub itself writes for a submitted form: a `### Label` heading per field, a
//! blank line and the answer, `_No response_` for an empty one, `- [X]`/`- [ ]` per checkbox,
//! the chosen options joined with `, `, and a fenced block for a text area with `render`.
//!
//! Sources (docs.github.com, 2026-12-04): "Syntax for issue forms", "Syntax for GitHub's form
//! schema" and "Configuring issue templates for your repository" (`config.yml`,
//! `blank_issues_enabled`, `contact_links`, and the chooser order: YAML forms before
//! Markdown templates, each alphanumerically by file name). The body format matches issues
//! GitHub created from forms (checked on public repositories with `gh api`).
//!
//! # Boundary
//!
//! Template files are untrusted text. YAML goes through the small reader in [`yaml`]; a file
//! it cannot read, or that is not a valid template, is listed in
//! [`IssueTemplates::problems`] and left out, never half-shown. Sizes are capped
//! ([`MAX_TEMPLATE_BYTES`], [`MAX_TEMPLATE_FILES`]).

pub(crate) mod yaml;

use std::cmp::Ordering;

use http::Method;
use http::header::ACCEPT;
use serde::Deserialize;

use crate::Client;
use crate::client::decode;
use crate::error::ApiError;
use crate::repos::RepoRef;

use self::yaml::Node;

/// Template files larger than this are skipped (GitHub's own templates are a few KB).
pub const MAX_TEMPLATE_BYTES: u64 = 128 * 1024;

/// At most this many files of the template folder are read.
pub const MAX_TEMPLATE_FILES: usize = 32;

/// The folder GitHub reads issue templates from, relative to the repository root.
pub const TEMPLATE_DIR: &str = ".github/ISSUE_TEMPLATE";

/// What GitHub writes for a form field left empty.
pub const NO_RESPONSE: &str = "_No response_";

/// One file of the template folder: its name (no directory) and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateFile {
    /// The file name, such as `bug_report.yml` or `config.yml`.
    pub filename: String,
    /// The file's text.
    pub text: String,
}

/// A repository's issue templates and chooser configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueTemplates {
    /// The templates in the chooser's order: forms, then Markdown templates, each by name.
    pub templates: Vec<IssueTemplate>,
    /// Whether blank issues are offered to everyone (`config.yml`; `true` without one). When
    /// `false`, GitHub still offers them to people with write access, marked for maintainers.
    pub blank_issues_enabled: bool,
    /// External links the chooser shows beside the templates.
    pub contact_links: Vec<ContactLink>,
    /// Files that were left out, with the reason.
    pub problems: Vec<TemplateProblem>,
}

impl Default for IssueTemplates {
    fn default() -> IssueTemplates {
        IssueTemplates {
            templates: Vec::new(),
            blank_issues_enabled: true,
            contact_links: Vec::new(),
            problems: Vec::new(),
        }
    }
}

/// An external link in the template chooser (`contact_links` in `config.yml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactLink {
    /// The link's title.
    pub name: String,
    /// Where it goes. Only `http` and `https` links are kept.
    pub url: String,
    /// One line about it.
    pub about: String,
}

/// A template file that could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateProblem {
    /// The file name.
    pub filename: String,
    /// Why it was left out, in words for the details view.
    pub reason: String,
}

/// One issue template: what the chooser shows and what it prefills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueTemplate {
    /// The file it came from.
    pub filename: String,
    /// The chooser title (`name`).
    pub name: String,
    /// The chooser description (`about` in Markdown, `description` in forms).
    pub about: String,
    /// The prefilled issue title; empty when none.
    pub title: String,
    /// Labels added to the issue (only applied when the user may set labels).
    pub labels: Vec<String>,
    /// People assigned to the issue (likewise).
    pub assignees: Vec<String>,
    /// The issue type's name, when the template sets one.
    pub issue_type: Option<String>,
    /// The body: Markdown text or form fields.
    pub content: TemplateContent,
}

/// What a template puts in the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateContent {
    /// A Markdown template: the body prefill.
    Markdown {
        /// The text after the front matter.
        body: String,
    },
    /// An issue form: plain labelled fields whose answers become the body.
    Form {
        /// The form's elements in order.
        elements: Vec<FormElement>,
    },
}

/// One element of an issue form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormElement {
    /// Explanatory Markdown shown in the form and not submitted.
    Markdown {
        /// The Markdown.
        value: String,
    },
    /// A single-line text field.
    Input(TextField),
    /// A multi-line text field.
    Textarea {
        /// The field.
        field: TextField,
        /// When set, the answer is submitted as a code block in this language.
        render: Option<String>,
    },
    /// A choice among options.
    Dropdown {
        /// The label, description and whether an answer is required.
        common: FieldCommon,
        /// The options, distinct and non-empty.
        options: Vec<String>,
        /// Whether several options may be chosen.
        multiple: bool,
        /// The index of the preselected option.
        default: Option<usize>,
    },
    /// A set of checkboxes.
    Checkboxes {
        /// The label and description (the set itself is never required; options are).
        common: FieldCommon,
        /// The checkboxes.
        options: Vec<CheckboxOption>,
    },
    /// A file upload field. Files cannot be attached from here; the field is shown with that
    /// explanation and submitted as [`NO_RESPONSE`].
    Upload {
        /// The label and description.
        common: FieldCommon,
    },
}

/// What every answerable field has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldCommon {
    /// The element's `id`, when the form gives one.
    pub id: Option<String>,
    /// The label, which is also the heading of its answer in the body.
    pub label: String,
    /// Guidance shown under the label (Markdown).
    pub description: String,
    /// Whether the form requires an answer. GitHub enforces it only in public repositories.
    pub required: bool,
}

/// A single- or multi-line text field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextField {
    /// Label, description and requirement.
    pub common: FieldCommon,
    /// Placeholder text shown while empty.
    pub placeholder: String,
    /// The prefilled answer.
    pub value: String,
}

/// One checkbox of a [`FormElement::Checkboxes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckboxOption {
    /// The label (Markdown: bold, italic, links).
    pub label: String,
    /// Whether it must be ticked.
    pub required: bool,
}

/// The answer to one form element, in the same order as the elements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    /// No answer is possible (Markdown and upload elements).
    None,
    /// The text of an input or text area.
    Text(String),
    /// The chosen option indexes of a dropdown, in option order.
    Chosen(Vec<usize>),
    /// Whether each checkbox is ticked.
    Checked(Vec<bool>),
}

impl IssueTemplates {
    /// Reads the files of the template folder. Files other than `.md`, `.yml` and `.yaml`
    /// are ignored; `config.yml` (or `.yaml`) configures the chooser.
    pub fn parse(files: Vec<TemplateFile>) -> IssueTemplates {
        let mut parsed = IssueTemplates::default();
        for file in files.into_iter().take(MAX_TEMPLATE_FILES) {
            let lower = file.filename.to_ascii_lowercase();
            if lower == "config.yml" || lower == "config.yaml" {
                parse_config(&file, &mut parsed);
                continue;
            }
            let result = if has_extension(&lower, &["yml", "yaml"]) {
                parse_form(&file)
            } else if has_extension(&lower, &["md"]) {
                parse_markdown(&file)
            } else {
                continue;
            };
            match result {
                Ok(template) => parsed.templates.push(template),
                Err(reason) => parsed.problems.push(TemplateProblem {
                    filename: file.filename,
                    reason,
                }),
            }
        }
        parsed.templates.sort_by(chooser_order);
        parsed
    }

    /// Whether the user may start a blank issue: always when the configuration allows it,
    /// and for people with write access ("maintainers only") when it does not.
    pub fn offers_blank_issue(&self, can_write: bool) -> bool {
        self.blank_issues_enabled || can_write
    }
}

impl IssueTemplate {
    /// The answers a form starts with: prefilled text, the default option, nothing ticked.
    /// Empty for a Markdown template.
    pub fn initial_values(&self) -> Vec<FieldValue> {
        let TemplateContent::Form { elements } = &self.content else {
            return Vec::new();
        };
        elements
            .iter()
            .map(|element| match element {
                FormElement::Markdown { .. } | FormElement::Upload { .. } => FieldValue::None,
                FormElement::Input(field) | FormElement::Textarea { field, .. } => {
                    FieldValue::Text(field.value.clone())
                }
                FormElement::Dropdown { default, .. } => {
                    FieldValue::Chosen(default.iter().copied().collect())
                }
                FormElement::Checkboxes { options, .. } => {
                    FieldValue::Checked(vec![false; options.len()])
                }
            })
            .collect()
    }
}

/// The labels of required fields that `values` leaves unanswered (a required checkbox counts
/// as its own label), in form order. The create sheet blocks submitting while this is not
/// empty, in public repositories only, as GitHub does.
pub fn missing_required(elements: &[FormElement], values: &[FieldValue]) -> Vec<String> {
    let mut missing = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let value = values.get(index).unwrap_or(&FieldValue::None);
        match (element, value) {
            (FormElement::Input(field) | FormElement::Textarea { field, .. }, value) => {
                let empty = !matches!(value, FieldValue::Text(text) if !text.trim().is_empty());
                if field.common.required && empty {
                    missing.push(field.common.label.clone());
                }
            }
            (FormElement::Dropdown { common, .. }, value) => {
                let empty = !matches!(value, FieldValue::Chosen(chosen) if !chosen.is_empty());
                if common.required && empty {
                    missing.push(common.label.clone());
                }
            }
            (FormElement::Checkboxes { options, .. }, value) => {
                let checked = match value {
                    FieldValue::Checked(checked) => checked.as_slice(),
                    _ => &[],
                };
                for (option_index, option) in options.iter().enumerate() {
                    if option.required && !checked.get(option_index).copied().unwrap_or(false) {
                        missing.push(option.label.clone());
                    }
                }
            }
            (FormElement::Upload { common }, _) if common.required => {
                missing.push(common.label.clone());
            }
            (FormElement::Markdown { .. } | FormElement::Upload { .. }, _) => {}
        }
    }
    missing
}

/// The issue body for a form's answers, as GitHub writes it: one `### Label` section per
/// answerable element, separated by blank lines; Markdown elements are not submitted.
pub fn render_form_body(elements: &[FormElement], values: &[FieldValue]) -> String {
    let mut sections = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let value = values.get(index).unwrap_or(&FieldValue::None);
        let (label, answer) = match element {
            FormElement::Markdown { .. } => continue,
            FormElement::Input(field) => (&field.common.label, text_answer(value)),
            FormElement::Textarea { field, render } => {
                let answer = text_answer(value);
                let answer = match render {
                    Some(language) if answer != NO_RESPONSE => {
                        format!("```{language}\n{answer}\n```")
                    }
                    _ => answer,
                };
                (&field.common.label, answer)
            }
            FormElement::Dropdown {
                common, options, ..
            } => {
                let chosen: Vec<&str> = match value {
                    FieldValue::Chosen(chosen) => chosen
                        .iter()
                        .filter_map(|index| options.get(*index).map(String::as_str))
                        .collect(),
                    _ => Vec::new(),
                };
                let answer = if chosen.is_empty() {
                    NO_RESPONSE.to_owned()
                } else {
                    chosen.join(", ")
                };
                (&common.label, answer)
            }
            FormElement::Checkboxes { common, options } => {
                let checked = match value {
                    FieldValue::Checked(checked) => checked.as_slice(),
                    _ => &[],
                };
                let lines: Vec<String> = options
                    .iter()
                    .enumerate()
                    .map(|(option_index, option)| {
                        let mark = if checked.get(option_index).copied().unwrap_or(false) {
                            'X'
                        } else {
                            ' '
                        };
                        format!("- [{mark}] {}", option.label)
                    })
                    .collect();
                (&common.label, lines.join("\n"))
            }
            FormElement::Upload { common } => (&common.label, NO_RESPONSE.to_owned()),
        };
        sections.push(format!("### {label}\n\n{answer}"));
    }
    sections.join("\n\n")
}

/// A text answer, trimmed of trailing whitespace, or [`NO_RESPONSE`] when blank.
/// Whether `filename` ends in one of `extensions` (compared without regard to case).
fn has_extension(filename: &str, extensions: &[&str]) -> bool {
    std::path::Path::new(filename)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extensions
                .iter()
                .any(|wanted| extension.eq_ignore_ascii_case(wanted))
        })
}

fn text_answer(value: &FieldValue) -> String {
    match value {
        FieldValue::Text(text) if !text.trim().is_empty() => text.trim_end().to_owned(),
        _ => NO_RESPONSE.to_owned(),
    }
}

/// Forms before Markdown templates, each by file name.
fn chooser_order(a: &IssueTemplate, b: &IssueTemplate) -> Ordering {
    let rank = |template: &IssueTemplate| match template.content {
        TemplateContent::Form { .. } => 0,
        TemplateContent::Markdown { .. } => 1,
    };
    rank(a)
        .cmp(&rank(b))
        .then_with(|| a.filename.cmp(&b.filename))
}

fn parse_config(file: &TemplateFile, parsed: &mut IssueTemplates) {
    let node = match yaml::parse(&file.text) {
        Ok(node) => node,
        Err(error) => {
            parsed.problems.push(TemplateProblem {
                filename: file.filename.clone(),
                reason: error.to_string(),
            });
            return;
        }
    };
    if let Some(enabled) = node.get("blank_issues_enabled").and_then(boolean) {
        parsed.blank_issues_enabled = enabled;
    }
    if let Some(Node::Seq(links)) = node.get("contact_links") {
        parsed.contact_links = links
            .iter()
            .filter_map(|link| {
                let url = text(link.get("url"));
                let web = url.starts_with("https://") || url.starts_with("http://");
                web.then(|| ContactLink {
                    name: text(link.get("name")),
                    url,
                    about: text(link.get("about")),
                })
            })
            .collect();
    }
}

/// A Markdown template: optional front matter between `---` lines, then the body.
fn parse_markdown(file: &TemplateFile) -> Result<IssueTemplate, String> {
    let source = file.text.strip_prefix('\u{feff}').unwrap_or(&file.text);
    let (front, body) = split_front_matter(source);
    let node = match front {
        Some(front) => yaml::parse(front).map_err(|error| format!("front matter {error}"))?,
        None => Node::Null,
    };
    let stem = file
        .filename
        .rsplit_once('.')
        .map_or(file.filename.as_str(), |(stem, _)| stem);
    let name = Some(text(node.get("name")))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| stem.to_owned());
    Ok(IssueTemplate {
        filename: file.filename.clone(),
        name,
        about: text(node.get("about")),
        title: text(node.get("title")),
        labels: list(node.get("labels")),
        assignees: list(node.get("assignees")),
        issue_type: optional_text(node.get("type")),
        content: TemplateContent::Markdown {
            body: body.trim_start_matches(['\r', '\n']).to_owned(),
        },
    })
}

/// Splits `---\n<front matter>\n---\n<body>`; text without a leading `---` line is all body.
fn split_front_matter(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (None, text);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            let front = rest.get(..offset).unwrap_or("");
            let body = rest.get(offset + line.len()..).unwrap_or("");
            return (Some(front), body);
        }
        offset += line.len();
    }
    (None, text)
}

/// An issue form. `name`, `description` and a non-empty `body` are required, as GitHub
/// requires them.
fn parse_form(file: &TemplateFile) -> Result<IssueTemplate, String> {
    let node = yaml::parse(&file.text).map_err(|error| error.to_string())?;
    let name = text(node.get("name"));
    if name.is_empty() {
        return Err("the form has no `name`".to_owned());
    }
    let Some(Node::Seq(body)) = node.get("body") else {
        return Err("the form has no `body` list".to_owned());
    };
    let elements = body
        .iter()
        .enumerate()
        .map(|(index, element)| {
            form_element(element).map_err(|reason| format!("body item {}: {reason}", index + 1))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if elements.is_empty() {
        return Err("the form's `body` is empty".to_owned());
    }
    Ok(IssueTemplate {
        filename: file.filename.clone(),
        name,
        about: text(node.get("description")),
        title: text(node.get("title")),
        labels: list(node.get("labels")),
        assignees: list(node.get("assignees")),
        issue_type: optional_text(node.get("type")),
        content: TemplateContent::Form { elements },
    })
}

fn form_element(node: &Node) -> Result<FormElement, String> {
    let kind = text(node.get("type"));
    let attributes = node.get("attributes").unwrap_or(&Node::Null);
    let validations = node.get("validations").unwrap_or(&Node::Null);
    let common = || -> Result<FieldCommon, String> {
        let label = text(attributes.get("label"));
        if label.is_empty() {
            return Err(format!("the `{kind}` has no `label`"));
        }
        Ok(FieldCommon {
            id: optional_text(node.get("id")),
            label,
            description: text(attributes.get("description")),
            required: validations
                .get("required")
                .and_then(boolean)
                .unwrap_or(false),
        })
    };
    let text_field = || -> Result<TextField, String> {
        Ok(TextField {
            common: common()?,
            placeholder: text(attributes.get("placeholder")),
            value: text(attributes.get("value")),
        })
    };
    match kind.as_str() {
        "markdown" => Ok(FormElement::Markdown {
            value: text(attributes.get("value")),
        }),
        "input" => Ok(FormElement::Input(text_field()?)),
        "textarea" => Ok(FormElement::Textarea {
            field: text_field()?,
            render: optional_text(attributes.get("render")),
        }),
        "dropdown" => {
            let options = list(attributes.get("options"));
            if options.is_empty() {
                return Err("the dropdown has no options".to_owned());
            }
            let default = attributes
                .get("default")
                .and_then(Node::as_str)
                .and_then(|index| index.trim().parse::<usize>().ok())
                .filter(|index| *index < options.len());
            Ok(FormElement::Dropdown {
                common: common()?,
                options,
                multiple: attributes
                    .get("multiple")
                    .and_then(boolean)
                    .unwrap_or(false),
                default,
            })
        }
        "checkboxes" => {
            let Some(Node::Seq(items)) = attributes.get("options") else {
                return Err("the checkboxes have no options".to_owned());
            };
            let options = items
                .iter()
                .map(|item| CheckboxOption {
                    label: text(item.get("label")),
                    required: item.get("required").and_then(boolean).unwrap_or(false),
                })
                .filter(|option| !option.label.is_empty())
                .collect::<Vec<_>>();
            if options.is_empty() {
                return Err("the checkboxes have no options".to_owned());
            }
            Ok(FormElement::Checkboxes {
                common: common()?,
                options,
            })
        }
        "upload" => Ok(FormElement::Upload { common: common()? }),
        "" => Err("an element has no `type`".to_owned()),
        _ => Err(format!("unknown element type `{kind}`")),
    }
}

/// A scalar's text, empty when absent or not a scalar.
fn text(node: Option<&Node>) -> String {
    node.and_then(Node::as_str).unwrap_or("").to_owned()
}

fn optional_text(node: Option<&Node>) -> Option<String> {
    Some(text(node)).filter(|value| !value.trim().is_empty())
}

/// A list given as a YAML sequence or a comma-separated string, without empty entries.
fn list(node: Option<&Node>) -> Vec<String> {
    match node {
        Some(Node::Seq(items)) => items
            .iter()
            .filter_map(Node::as_str)
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Node::Scalar(text)) => text
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// YAML 1.2's booleans as GitHub reads them.
fn boolean(node: &Node) -> Option<bool> {
    match node.as_str()?.trim() {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

const CONTENTS_DIR_ROUTE: &str = "GET /repos/{owner}/{repo}/contents/.github/ISSUE_TEMPLATE";
const CONTENTS_FILE_ROUTE: &str = "GET /repos/{owner}/{repo}/contents/{path}";

/// The raw media type of the contents endpoint: the file's bytes instead of base64 JSON.
const RAW: &str = "application/vnd.github.raw+json";

#[derive(Deserialize)]
struct WireContentEntry {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    size: u64,
}

impl Client {
    /// The files of `repo`'s `.github/ISSUE_TEMPLATE/` folder on its default branch, through
    /// the contents API (one request for the listing, one per template file). A repository
    /// without the folder has none (the 404 is that answer, not an error). Files that are not
    /// templates, and files over [`MAX_TEMPLATE_BYTES`], are not fetched.
    pub async fn issue_template_files(
        &self,
        repo: &RepoRef,
    ) -> Result<Vec<TemplateFile>, ApiError> {
        let url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "contents",
            ".github",
            "ISSUE_TEMPLATE",
        ]);
        let response = match self
            .send_ok(self.request(Method::GET, url, CONTENTS_DIR_ROUTE)?)
            .await
        {
            Ok(response) => response,
            Err(ApiError::NotFound) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        // A file at that path (not a folder) decodes as an object, not a list: no templates.
        let Ok(entries) = decode::<Vec<WireContentEntry>>(CONTENTS_DIR_ROUTE, &response.body)
        else {
            return Ok(Vec::new());
        };
        let mut wanted: Vec<WireContentEntry> = entries
            .into_iter()
            .filter(|entry| entry.kind == "file" && entry.size <= MAX_TEMPLATE_BYTES)
            .filter(|entry| has_extension(&entry.name, &["md", "yml", "yaml"]))
            .collect();
        wanted.sort_by(|a, b| a.name.cmp(&b.name));
        wanted.truncate(MAX_TEMPLATE_FILES);
        let mut files = Vec::with_capacity(wanted.len());
        for entry in wanted {
            let url = self.rest_url(&[
                "repos",
                &repo.owner,
                &repo.name,
                "contents",
                ".github",
                "ISSUE_TEMPLATE",
                &entry.name,
            ]);
            let request = self
                .request(Method::GET, url, CONTENTS_FILE_ROUTE)?
                .header(ACCEPT, http::HeaderValue::from_static(RAW));
            let response = self.send_ok(request).await?;
            files.push(TemplateFile {
                filename: entry.name,
                text: String::from_utf8_lossy(&response.body).into_owned(),
            });
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FieldValue, FormElement, IssueTemplates, NO_RESPONSE, TemplateContent, TemplateFile,
        missing_required, render_form_body,
    };

    fn file(name: &str, text: &str) -> TemplateFile {
        TemplateFile {
            filename: name.to_owned(),
            text: text.to_owned(),
        }
    }

    const BUG_FORM: &str = r#"name: Bug Report
description: File a bug report.
title: "[Bug]: "
labels: ["bug", "triage"]
assignees:
  - octocat
type: bug
body:
  - type: markdown
    attributes:
      value: |
        Thanks for taking the time to fill out this bug report!
  - type: input
    id: contact
    attributes:
      label: Contact Details
      placeholder: ex. email@example.com
    validations:
      required: false
  - type: textarea
    id: what-happened
    attributes:
      label: What happened?
      value: "A bug happened!"
    validations:
      required: true
  - type: dropdown
    id: browsers
    attributes:
      label: What browsers are you seeing the problem on?
      multiple: true
      options:
        - Firefox
        - Chrome
        - Safari
  - type: textarea
    id: logs
    attributes:
      label: Relevant log output
      render: shell
  - type: checkboxes
    id: terms
    attributes:
      label: Code of Conduct
      options:
        - label: I agree to follow this project's Code of Conduct
          required: true
        - label: I searched existing issues
  - type: upload
    id: screenshots
    attributes:
      label: Upload screenshots
"#;

    #[test]
    fn a_form_reads_its_metadata_and_fields() {
        let parsed = IssueTemplates::parse(vec![file("bug.yml", BUG_FORM)]);
        assert_eq!(parsed.problems, Vec::new());
        let template = &parsed.templates[0];
        assert_eq!(template.name, "Bug Report");
        assert_eq!(template.about, "File a bug report.");
        assert_eq!(template.title, "[Bug]: ");
        assert_eq!(template.labels, ["bug", "triage"]);
        assert_eq!(template.assignees, ["octocat"]);
        assert_eq!(template.issue_type.as_deref(), Some("bug"));
        let TemplateContent::Form { elements } = &template.content else {
            panic!("a form");
        };
        assert_eq!(elements.len(), 7);
        let FormElement::Dropdown {
            multiple, options, ..
        } = &elements[3]
        else {
            panic!("{:?}", elements[3]);
        };
        assert!(*multiple);
        assert_eq!(options.len(), 3);
        assert!(
            matches!(&elements[4], FormElement::Textarea { render: Some(r), .. } if r == "shell")
        );
    }

    #[test]
    fn form_answers_render_as_github_writes_them() {
        let parsed = IssueTemplates::parse(vec![file("bug.yml", BUG_FORM)]);
        let template = &parsed.templates[0];
        let TemplateContent::Form { elements } = &template.content else {
            panic!("a form");
        };
        let mut values = template.initial_values();
        assert_eq!(values[2], FieldValue::Text("A bug happened!".to_owned()));
        values[1] = FieldValue::Text(String::new());
        values[3] = FieldValue::Chosen(vec![0, 2]);
        values[4] = FieldValue::Text("panic at main.rs:3\n\n".to_owned());
        values[5] = FieldValue::Checked(vec![true, false]);
        let body = render_form_body(elements, &values);
        let expected = [
            "### Contact Details\n\n_No response_",
            "### What happened?\n\nA bug happened!",
            "### What browsers are you seeing the problem on?\n\nFirefox, Safari",
            "### Relevant log output\n\n```shell\npanic at main.rs:3\n```",
            "### Code of Conduct\n\n- [X] I agree to follow this project's Code of Conduct\n- [ ] I searched existing issues",
            "### Upload screenshots\n\n_No response_",
        ]
        .join("\n\n");
        assert_eq!(body, expected);
    }

    #[test]
    fn an_empty_render_field_is_no_response_not_an_empty_fence() {
        let parsed = IssueTemplates::parse(vec![file("bug.yml", BUG_FORM)]);
        let TemplateContent::Form { elements } = &parsed.templates[0].content else {
            panic!("a form");
        };
        let body = render_form_body(elements, &parsed.templates[0].initial_values());
        assert!(
            body.contains(&format!("### Relevant log output\n\n{NO_RESPONSE}")),
            "{body}"
        );
        assert!(!body.contains("```"), "{body}");
    }

    #[test]
    fn required_fields_and_checkboxes_are_reported_until_answered() {
        let parsed = IssueTemplates::parse(vec![file("bug.yml", BUG_FORM)]);
        let template = &parsed.templates[0];
        let TemplateContent::Form { elements } = &template.content else {
            panic!("a form");
        };
        let mut values = template.initial_values();
        values[2] = FieldValue::Text("  ".to_owned());
        assert_eq!(
            missing_required(elements, &values),
            [
                "What happened?",
                "I agree to follow this project's Code of Conduct"
            ]
        );
        values[2] = FieldValue::Text("It crashed".to_owned());
        values[5] = FieldValue::Checked(vec![true, false]);
        assert_eq!(missing_required(elements, &values), Vec::<String>::new());
    }

    #[test]
    fn markdown_templates_read_front_matter_and_body() {
        let text = "---\nname: 🐞 Bug\nabout: File a bug/issue\ntitle: '[BUG] <title>'\nlabels: Bug, Needs Triage\nassignees: ''\n\n---\n\n### Current Behavior:\n<!-- describe -->\n";
        let parsed = IssueTemplates::parse(vec![
            file("bug.md", text),
            file("plain.md", "Just a body\n"),
        ]);
        assert_eq!(parsed.problems, Vec::new());
        let bug = &parsed.templates[0];
        assert_eq!(bug.name, "🐞 Bug");
        assert_eq!(bug.about, "File a bug/issue");
        assert_eq!(bug.title, "[BUG] <title>");
        assert_eq!(bug.labels, ["Bug", "Needs Triage"]);
        assert_eq!(bug.assignees, Vec::<String>::new());
        assert_eq!(
            bug.content,
            TemplateContent::Markdown {
                body: "### Current Behavior:\n<!-- describe -->\n".to_owned()
            }
        );
        let plain = &parsed.templates[1];
        assert_eq!(plain.name, "plain");
        assert_eq!(
            plain.content,
            TemplateContent::Markdown {
                body: "Just a body\n".to_owned()
            }
        );
    }

    #[test]
    fn the_chooser_lists_forms_first_then_markdown_by_file_name() {
        let form = |name: &str| {
            file(
                name,
                "name: F\ndescription: d\nbody:\n- type: input\n  attributes:\n    label: L\n",
            )
        };
        let parsed = IssueTemplates::parse(vec![
            file("a_question.md", "---\nname: Q\nabout: q\n---\n"),
            form("20_feature.yml"),
            file("notes.txt", "ignored"),
            form("10_bug.yaml"),
        ]);
        let order: Vec<&str> = parsed
            .templates
            .iter()
            .map(|template| template.filename.as_str())
            .collect();
        assert_eq!(order, ["10_bug.yaml", "20_feature.yml", "a_question.md"]);
    }

    #[test]
    fn config_disables_blank_issues_and_lists_web_links_only() {
        let config = "blank_issues_enabled: false\ncontact_links:\n  - name: GitHub Community Support\n    url: https://github.com/orgs/community/discussions\n    about: Please ask and answer questions here.\n  - name: Bad\n    url: javascript:alert(1)\n    about: no\n";
        let parsed = IssueTemplates::parse(vec![file("config.yml", config)]);
        assert!(!parsed.blank_issues_enabled);
        assert!(!parsed.offers_blank_issue(false));
        assert!(parsed.offers_blank_issue(true));
        assert_eq!(parsed.contact_links.len(), 1);
        assert_eq!(parsed.contact_links[0].name, "GitHub Community Support");
        assert!(IssueTemplates::parse(Vec::new()).offers_blank_issue(false));
    }

    #[test]
    fn invalid_templates_are_listed_as_problems_not_shown() {
        let parsed = IssueTemplates::parse(vec![
            file("anchor.yml", "name: &a X\ndescription: d\nbody: []\n"),
            file("nobody.yml", "name: X\ndescription: d\n"),
            file(
                "badtype.yml",
                "name: X\ndescription: d\nbody:\n- type: slider\n",
            ),
            file(
                "nolabel.yml",
                "name: X\ndescription: d\nbody:\n- type: input\n",
            ),
        ]);
        assert_eq!(parsed.templates, []);
        let reasons: Vec<(&str, &str)> = parsed
            .problems
            .iter()
            .map(|problem| (problem.filename.as_str(), problem.reason.as_str()))
            .collect();
        assert_eq!(
            reasons,
            [
                (
                    "anchor.yml",
                    "line 1: anchors and aliases are not supported"
                ),
                ("nobody.yml", "the form has no `body` list"),
                ("badtype.yml", "body item 1: unknown element type `slider`"),
                ("nolabel.yml", "body item 1: the `input` has no `label`"),
            ]
        );
    }
}
