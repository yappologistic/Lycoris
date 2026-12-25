//! [`IssueCreateView`]: the new-issue sheet. It opens in the sheet, not a
//! dialog, over the Issues screen's list (Ctrl+I).
//!
//! - **Templates**: when the repository has `.github/ISSUE_TEMPLATE/` files, a select above
//!   the title chooses one: issue forms first, then Markdown templates, each by name, and
//!   "Blank issue" unless `config.yml` turns blank issues off for people without write access.
//!   Contact links from `config.yml` show under the select and open in the browser.
//! - **Title**, then the **body**: a Write/Preview editor for a blank issue
//!   or a Markdown template (prefilled with its body), or the form's fields as plain controls
//!   (text fields, text areas, selects, checkbox lists). A form serializes the way GitHub
//!   does (`### Label\n\nvalue`, [`render_form_body`]); upload fields cannot be filled here,
//!   so a template that requires one is continued on GitHub.
//! - **Metadata**: labels and assignees, starting as the template's. People with write
//!   access change them with the shared label and people pickers; GitHub keeps them only for
//!   people with triage access.
//! - **Create issue** (Ctrl+Enter) sends `POST /repos/{owner}/{repo}/issues` through
//!   [`GitHubWrites`](lycoris_state::GitHubWrites). Required fields block it with their names.
//!   On success the sheet asks the screen to open the new issue; a repository with issues
//!   turned off answers 410, which the sheet says in words.
//! - **Draft**: the title and body typed are kept per repository in the
//!   [`DraftStore`](lycoris_state::DraftStore) and fill the sheet again when it reopens, also
//!   after a restart, in its first frame. A template never replaces typed text: with a kept
//!   body the sheet opens on the first choice that shows the body. A sheet still showing only
//!   its template keeps nothing. A form's answers are not in the draft, so Esc leaves a form
//!   with answers open and Cancel discards them; while another repository or issue is on
//!   screen, the Issues screen keeps the whole sheet ([`IssueCreateView::holds_answers`]).
//!   Creating the issue clears the draft, also
//!   when the sheet was cancelled while the request was on its way: the write queue still
//!   sends it.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Actor, CreatedIssue, FieldValue, FormElement, IssueTemplate, IssueTemplates, Label, NewIssue,
    RepoRef, TemplateContent, missing_required, render_form_body,
};
use lycoris_state::{
    Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey, NewWrite, WriteError,
    load_issue_templates,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, CheckState, Checkbox, LabelChip, Segmented, Select, Spinner,
    StyledExt as _, TextArea, TextAreaEvent, TextInput, TextInputEvent,
};

use super::actions::{Back, SubmitIssue};
use crate::AppState;
use crate::conversation::{
    LabelPicker, LabelPickerEvent, MetaSection, PeoplePicker, PeoplePickerEvent,
};
use crate::markdown::{self, LinkContext, MarkdownView, Rendered};

/// The metadata picker open in the sheet.
enum Picker {
    Labels(Entity<LabelPicker>),
    Assignees(Entity<PeoplePicker>),
}

/// What the sheet asks its screen to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CreateEvent {
    /// The issue was created: open issue `number`.
    Created(u64),
    /// Close the sheet without creating anything.
    Cancelled,
}

/// The repository's templates, as far as they are known.
#[derive(Debug, Clone)]
enum Templates {
    Loading,
    Ready(IssueTemplates),
}

/// What the sheet is filling in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    /// A blank issue: title and free body.
    Blank,
    /// The template at this index of [`IssueTemplates::templates`].
    Template(usize),
}

/// The control of one form element.
enum Field {
    /// Text shown to the reader, never submitted.
    Markdown(Rendered),
    /// A one-line answer.
    Text(Entity<TextInput>),
    /// A multi-line answer.
    Area(Entity<TextArea>),
    /// The chosen options of a dropdown.
    Choice(Vec<usize>),
    /// The ticked boxes of a checkbox list.
    Checks(Vec<bool>),
    /// An upload field: attached on GitHub after creating.
    Upload,
}

/// The new-issue sheet for one repository.
pub struct IssueCreateView {
    focus: FocusHandle,
    repo: RemoteRepo,
    /// Whether the signed-in user has write access (blank issues stay available to them).
    can_write: bool,
    templates: Templates,
    choice: Option<Choice>,
    title: Entity<TextInput>,
    body: Entity<TextArea>,
    preview: bool,
    rendered: Rendered,
    fields: Vec<Field>,
    /// The form's answers as it opened: with others, Esc keeps the sheet.
    unanswered: Vec<FieldValue>,
    labels: Vec<Label>,
    assignees: Vec<Actor>,
    picker: Option<(Picker, Subscription)>,
    error: Option<SharedString>,
    sending: Option<Task<()>>,
    tasks: Vec<Task<()>>,
    subscriptions: Vec<Subscription>,
    /// Where the typed title and body are kept; `None` while signed out of the host.
    draft: Option<DraftKey>,
}

impl EventEmitter<CreateEvent> for IssueCreateView {}

impl std::fmt::Debug for IssueCreateView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssueCreateView")
            .field("repo", &self.repo)
            .field("choice", &self.choice)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// The words for a failed create.
pub(crate) fn create_error(error: &WriteError) -> SharedString {
    match error {
        // 410 Gone is GitHub's answer when the repository has issues turned off.
        WriteError::Gone => "Issues are turned off for this repository.".into(),
        other => other.to_string().into(),
    }
}

/// The address GitHub's own new-issue page for `template` has.
fn new_issue_url(repo: &RemoteRepo, template: Option<&str>) -> String {
    let base = format!(
        "https://{}/{}/{}/issues/new",
        repo.host, repo.owner, repo.name
    );
    match template {
        Some(filename) => format!("{base}?template={filename}"),
        None => base,
    }
}

/// The choices the template select offers, in order, for `templates`.
pub(crate) fn choices(templates: &IssueTemplates, can_write: bool) -> Vec<Choice> {
    let mut choices: Vec<Choice> = (0..templates.templates.len())
        .map(Choice::Template)
        .collect();
    if templates.offers_blank_issue(can_write) {
        choices.push(Choice::Blank);
    }
    choices
}

/// Whether `choice` is an issue form, which has fields in place of the body.
fn is_form(templates: &IssueTemplates, choice: Choice) -> bool {
    match choice {
        Choice::Template(index) => templates
            .templates
            .get(index)
            .is_some_and(|template| matches!(template.content, TemplateContent::Form { .. })),
        Choice::Blank => false,
    }
}

impl IssueCreateView {
    /// The sheet for `repo`, loading its templates, with the title focused.
    pub(crate) fn new(
        repo: RemoteRepo,
        can_write: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        // The title's size as the issue will show it.
        let title_style = cx.theme().typography.xxl();
        let title = cx.new(|cx| {
            TextInput::new(window, cx)
                .borderless()
                .text_style(title_style)
                .placeholder("Title")
        });
        let body = cx.new(|cx| {
            TextArea::new(cx)
                .placeholder("Describe the issue. Markdown works.")
                .rows(8, 24)
        });
        let subscriptions = vec![
            cx.subscribe_in(&title, window, |this, _, event, window, cx| match event {
                TextInputEvent::Changed => {
                    this.clear_error(cx);
                    this.keep_draft(cx);
                }
                TextInputEvent::Confirmed => this.focus_first_field(window, cx),
                // Esc goes on to the sheet's own binding (`Back`).
                TextInputEvent::Cancelled | TextInputEvent::Focused | TextInputEvent::Blurred => {}
            }),
            cx.subscribe_in(&body, window, Self::on_area_event),
        ];
        title.focus_handle(cx).focus(window, cx);
        let mut view = Self {
            focus: cx.focus_handle(),
            repo,
            can_write,
            templates: Templates::Loading,
            choice: None,
            title,
            body,
            preview: false,
            rendered: Rendered::default(),
            fields: Vec::new(),
            unanswered: Vec::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            picker: None,
            error: None,
            sending: None,
            tasks: Vec::new(),
            subscriptions,
            draft: None,
        };
        view.restore_draft(cx);
        view.load_templates(window, cx);
        view
    }

    /// Fills the title and body from the kept draft, from memory (the first frame shows it).
    fn restore_draft(&mut self, cx: &mut Context<'_, Self>) {
        let state = AppState::global(cx);
        let Some(account) = state
            .session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            return;
        };
        let key = DraftKey::GitHub(GitHubDraftKey {
            account,
            repo: self.repo.clone(),
            item: DraftItem::NewIssue,
            slot: DraftSlot::Comment,
        });
        if let Some(Draft::Titled { title, body }) = state.drafts.read(cx).get(&key).cloned() {
            self.title
                .update(cx, |field, cx| field.set_text(&title, cx));
            self.body.update(cx, |field, cx| field.set_text(&body, cx));
        }
        self.draft = Some(key);
    }

    /// Keeps the typed title and body (in memory now, on disk once typing stops); a sheet
    /// showing only its template keeps nothing.
    fn keep_draft(&mut self, cx: &mut Context<'_, Self>) {
        let Some(key) = self.draft.clone() else {
            return;
        };
        let (template_title, template_body) = self.template_text();
        let title = self.title.read(cx).text().to_owned();
        let body = self.body.read(cx).text().to_owned();
        let draft = if title == template_title && body == template_body {
            Draft::text(String::new())
        } else {
            Draft::Titled { title, body }
        };
        let store = AppState::global(cx).drafts.clone();
        store.update(cx, |store, cx| store.set(key, draft, cx));
    }

    /// The chosen template's title and Markdown body (empty for none or a form).
    fn template_text(&self) -> (String, String) {
        let title = self
            .template()
            .map_or_default(|template| template.title.clone());
        let body = match self.template().map(|template| &template.content) {
            Some(TemplateContent::Markdown { body }) => body.clone(),
            _ => String::new(),
        };
        (title, body)
    }

    /// Whether the viewer has write access, once the list has read it: blank issues and the
    /// metadata pickers depend on it.
    pub(crate) fn set_can_write(&mut self, can_write: bool, cx: &mut Context<'_, Self>) {
        if self.can_write != can_write {
            self.can_write = can_write;
            cx.notify();
        }
    }

    /// The title field.
    pub fn title_field(&self) -> &Entity<TextInput> {
        &self.title
    }

    /// The body editor (blank issues and Markdown templates).
    pub fn body_field(&self) -> &Entity<TextArea> {
        &self.body
    }

    /// The message under the form after a failed attempt.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The templates, once loaded.
    pub fn templates(&self) -> Option<&IssueTemplates> {
        match &self.templates {
            Templates::Ready(templates) => Some(templates),
            Templates::Loading => None,
        }
    }

    fn template(&self) -> Option<&IssueTemplate> {
        match self.choice? {
            Choice::Template(index) => self.templates()?.templates.get(index),
            Choice::Blank => None,
        }
    }

    fn load_templates(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let state = AppState::global(cx);
        let client = state.session.read(cx).client_for_repo(&self.repo);
        let local = state
            .workspace
            .read(cx)
            .active(cx)
            .filter(|_| crate::active_github_repository(cx).as_ref() == Some(&self.repo))
            .and_then(|model| model.read(cx).repository().cloned());
        let repo = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        let load = cx.background_spawn(load_issue_templates(local, client, repo));
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let templates = load.await.unwrap_or_else(|error| {
                tracing::debug!(%error, "reading the issue templates failed");
                IssueTemplates::default()
            });
            let _ = this.update_in(cx, |this, window, cx| {
                let choices = choices(&templates, this.can_write);
                // A kept body needs a choice that shows it.
                let keeps_body = !this.body.read(cx).text().is_empty();
                let first = choices
                    .iter()
                    .find(|choice| keeps_body && !is_form(&templates, **choice))
                    .or(choices.first())
                    .copied();
                this.templates = Templates::Ready(templates);
                if let Some(first) = first {
                    this.choose(first, window, cx);
                }
                cx.notify();
            });
        }));
    }

    /// Fills the sheet from `choice`: the template's title, body or fields, labels and
    /// assignees. Text typed into the title or the body is kept unless it is still the previous
    /// template's.
    pub(crate) fn choose(
        &mut self,
        choice: Choice,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (previous_title, previous_body) = self.template_text();
        self.choice = Some(choice);
        self.error = None;
        self.preview = false;
        self.fields.clear();
        let template = self.template().cloned();
        let (title, body) = self.template_text();
        let replaceable = |typed: &str, previous: &str| typed.is_empty() || typed == previous;
        if replaceable(self.title.read(cx).text(), &previous_title) {
            self.title
                .update(cx, |field, cx| field.set_text(&title, cx));
        }
        if replaceable(self.body.read(cx).text(), &previous_body) {
            self.body.update(cx, |field, cx| field.set_text(&body, cx));
        }
        // Colours are unknown until the label picker loads them: the chips show muted.
        self.labels = template.as_ref().map_or_else(Vec::new, |template| {
            template
                .labels
                .iter()
                .map(|name| Label {
                    name: name.clone(),
                    color: String::new(),
                    description: None,
                })
                .collect()
        });
        self.assignees = template.as_ref().map_or_else(Vec::new, |template| {
            template
                .assignees
                .iter()
                .map(|login| Actor {
                    login: login.clone(),
                    avatar_url: String::new(),
                    is_bot: false,
                })
                .collect()
        });
        if let Some(template) = template
            && let TemplateContent::Form { elements } = &template.content
        {
            self.build_fields(elements, &template.initial_values(), window, cx);
        }
        self.unanswered = self.values(cx);
        cx.notify();
    }

    fn build_fields(
        &mut self,
        elements: &[FormElement],
        values: &[FieldValue],
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let context = LinkContext::from(&self.repo);
        for (index, element) in elements.iter().enumerate() {
            let value = values.get(index);
            let field = match element {
                FormElement::Markdown { value } => {
                    let render = markdown::render(value.clone(), context.clone(), cx);
                    self.tasks.push(cx.spawn(async move |this, cx| {
                        let rendered = render.await;
                        let _ = this.update(cx, |this, cx| {
                            if let Some(Field::Markdown(slot)) = this.fields.get_mut(index) {
                                *slot = rendered;
                                cx.notify();
                            }
                        });
                    }));
                    Field::Markdown(Rendered::default())
                }
                FormElement::Input(field) => {
                    let text = text_value(value);
                    let placeholder = field.placeholder.clone();
                    let input = cx.new(|cx| {
                        TextInput::new(window, cx)
                            .placeholder(placeholder)
                            .with_text(&text)
                    });
                    self.subscriptions
                        .push(cx.subscribe(&input, |this, _, event, cx| {
                            if matches!(event, TextInputEvent::Changed) {
                                this.clear_error(cx);
                            }
                        }));
                    Field::Text(input)
                }
                FormElement::Textarea { field, .. } => {
                    let text = text_value(value);
                    let placeholder = field.placeholder.clone();
                    let area = cx.new(|cx| {
                        TextArea::new(cx)
                            .placeholder(placeholder)
                            .with_text(&text)
                            .rows(3, 16)
                    });
                    self.subscriptions
                        .push(cx.subscribe_in(&area, window, Self::on_area_event));
                    Field::Area(area)
                }
                FormElement::Dropdown { .. } => Field::Choice(match value {
                    Some(FieldValue::Chosen(chosen)) => chosen.clone(),
                    _ => Vec::new(),
                }),
                FormElement::Checkboxes { options, .. } => Field::Checks(match value {
                    Some(FieldValue::Checked(checked)) => checked.clone(),
                    _ => vec![false; options.len()],
                }),
                FormElement::Upload { .. } => Field::Upload,
            };
            self.fields.push(field);
        }
    }

    fn on_area_event(
        &mut self,
        _: &Entity<TextArea>,
        event: &TextAreaEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextAreaEvent::Changed => {
                self.clear_error(cx);
                self.keep_draft(cx);
            }
            TextAreaEvent::Confirmed => self.submit(window, cx),
            // Esc goes on to the sheet's own binding (`Back`).
            TextAreaEvent::Cancelled => {}
        }
    }

    fn clear_error(&mut self, cx: &mut Context<'_, Self>) {
        if self.error.take().is_some() {
            cx.notify();
        }
    }

    /// Esc closes the sheet, whose title and body the draft keeps. The answers of a form are
    /// kept nowhere: with any, the sheet stays, so a slip of the finger never loses them, and
    /// says that Cancel discards them.
    fn escape(&mut self, cx: &mut Context<'_, Self>) {
        if self.values(cx) == self.unanswered {
            cx.emit(CreateEvent::Cancelled);
        } else {
            self.error = Some("Press Cancel to close the form and discard your answers.".into());
            cx.notify();
        }
    }

    /// Whether the sheet holds choices only it knows, which the draft does not keep: a form's
    /// answers, or labels and assignees other than the template's. Not once it is being sent:
    /// it is the write queue's then.
    pub fn holds_answers(&self, cx: &App) -> bool {
        let template = self.template();
        let labels = template.map_or(&[][..], |template| &template.labels);
        let assignees = template.map_or(&[][..], |template| &template.assignees);
        self.sending.is_none()
            && (self.values(cx) != self.unanswered
                || !self.labels.iter().map(|label| &label.name).eq(labels)
                || !self
                    .assignees
                    .iter()
                    .map(|actor| &actor.login)
                    .eq(assignees))
    }

    fn focus_first_field(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let first = self.fields.iter().find_map(|field| match field {
            Field::Text(input) => Some(input.focus_handle(cx)),
            Field::Area(area) => Some(area.focus_handle(cx)),
            _ => None,
        });
        match first {
            Some(handle) => handle.focus(window, cx),
            None if self.uses_body() => self.body.focus_handle(cx).focus(window, cx),
            None => {}
        }
    }

    /// Whether the body editor shows (a blank issue or a Markdown template).
    fn uses_body(&self) -> bool {
        !matches!(
            self.template().map(|template| &template.content),
            Some(TemplateContent::Form { .. })
        )
    }

    /// The answers of the form's fields, in element order.
    fn values(&self, cx: &App) -> Vec<FieldValue> {
        self.fields
            .iter()
            .map(|field| match field {
                Field::Markdown(_) | Field::Upload => FieldValue::None,
                Field::Text(input) => FieldValue::Text(input.read(cx).text().to_owned()),
                Field::Area(area) => FieldValue::Text(area.read(cx).text().to_owned()),
                Field::Choice(chosen) => FieldValue::Chosen(chosen.clone()),
                Field::Checks(checked) => FieldValue::Checked(checked.clone()),
            })
            .collect()
    }

    /// The issue the sheet would create now, or why it cannot.
    pub(crate) fn new_issue(&self, cx: &App) -> Result<NewIssue, SharedString> {
        let title = self.title.read(cx).text().trim().to_owned();
        if title.is_empty() {
            return Err("Enter a title.".into());
        }
        let template = self.template();
        let body = match template.map(|template| &template.content) {
            Some(TemplateContent::Form { elements }) => {
                let values = self.values(cx);
                let missing = missing_required(elements, &values);
                if !missing.is_empty() {
                    // A label that ends in its own punctuation ("What happened?") gets no
                    // full stop after it.
                    let fields = missing.join(", ");
                    let stop = if fields.ends_with(['?', '!', '.']) {
                        ""
                    } else {
                        "."
                    };
                    return Err(format!("Fill in the required fields: {fields}{stop}").into());
                }
                render_form_body(elements, &values)
            }
            _ => self.body.read(cx).text().to_owned(),
        };
        Ok(NewIssue {
            title,
            body,
            labels: self.labels.iter().map(|label| label.name.clone()).collect(),
            assignees: self
                .assignees
                .iter()
                .map(|actor| actor.login.clone())
                .collect(),
            milestone: None,
            issue_type: template.and_then(|template| template.issue_type.clone()),
        })
    }

    /// Sends the issue; on success the screen opens it.
    pub(crate) fn submit(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.sending.is_some() || self.choice.is_none() {
            return;
        }
        let issue = match self.new_issue(cx) {
            Ok(issue) => issue,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        let state = AppState::global(cx);
        let Some(account) = state
            .session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            self.error = Some(format!("Sign in to {} to create issues.", self.repo.host).into());
            cx.notify();
            return;
        };
        let repo = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        let write = NewWrite::new(account, "Open an issue", issue.write(&repo));
        let writes = state.github.writes.clone();
        let drafts = state.drafts.clone();
        let draft = self.draft.clone();
        // What is kept while the issue is sent. Once the sheet was cancelled and opened again,
        // the user may have written another issue by the time GitHub answers this one.
        let sent = draft
            .as_ref()
            .and_then(|key| drafts.read(cx).get(key).cloned());
        let submitted = writes.update(cx, |writes, cx| writes.submit(write, cx));
        // The write goes on in the queue when the sheet is cancelled meanwhile, so the answer
        // is awaited apart from the sheet: an issue GitHub made has no draft left, sheet or no
        // sheet. Left behind, the next "New issue" would offer the same issue a second time.
        let (answer, answered) = futures::channel::oneshot::channel();
        cx.spawn(async move |_, cx| {
            let result = submitted
                .result
                .await
                .map(|body| CreatedIssue::from_response(&body));
            if let (Ok(Ok(_)), Some(key)) = (&result, &draft) {
                cx.update(|cx| {
                    drafts.update(cx, |store, cx| {
                        if store.get(key) == sent.as_ref() {
                            store.clear(key, cx);
                        }
                    });
                });
            }
            // Nobody listens once the sheet is gone.
            let _ = answer.send(result);
        })
        .detach();
        self.sending = Some(cx.spawn(async move |this, cx| {
            let Ok(result) = answered.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.sending = None;
                match result {
                    Ok(Ok(created)) => cx.emit(CreateEvent::Created(created.number)),
                    Ok(Err(error)) => this.error = Some(error.to_string().into()),
                    Err(error) => this.error = Some(create_error(&error)),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_preview(&mut self, preview: bool, cx: &mut Context<'_, Self>) {
        self.preview = preview;
        if preview {
            let render = markdown::render(
                self.body.read(cx).text().to_owned(),
                LinkContext::from(&self.repo),
                cx,
            );
            self.tasks.push(cx.spawn(async move |this, cx| {
                let rendered = render.await;
                let _ = this.update(cx, |this, cx| {
                    this.rendered = rendered;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    // Drawing.

    fn render_header(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let sending = self.sending.is_some();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(cx.theme().panel_header_height())
            .px_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                div()
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    .child("New issue"),
            )
            .child(
                div()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(format!("{}/{}", self.repo.owner, self.repo.name)),
            )
            .child(div().flex_1())
            .child(
                Button::new("issue-create-cancel", "Cancel")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CreateEvent::Cancelled))),
            )
            .child(
                Button::new("issue-create-submit", "Create issue")
                    .primary()
                    .size(ButtonSize::Sm)
                    .loading(sending)
                    .disabled(self.choice.is_none())
                    .tooltip("Create issue", Some("Ctrl+Enter".into()))
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
    }

    fn render_template_select(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let templates = self.templates()?;
        if templates.templates.is_empty() {
            return None;
        }
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let choices = choices(templates, self.can_write);
        let selected = self
            .choice
            .and_then(|choice| choices.iter().position(|candidate| *candidate == choice));
        let select = choices
            .iter()
            .fold(Select::new("issue-template"), |select, choice| {
                select.option(match choice {
                    Choice::Template(index) => templates
                        .templates
                        .get(*index)
                        .map_or_else(String::new, |template| template.name.clone()),
                    Choice::Blank => "Blank issue".to_owned(),
                })
            });
        let view = cx.entity().downgrade();
        let about = self
            .template()
            .map(|template| template.about.clone())
            .filter(|about| !about.is_empty());
        let links = templates
            .contact_links
            .iter()
            .enumerate()
            .map(|(index, link)| {
                let url = link.url.clone();
                div()
                    .id(("issue-contact-link", index))
                    .flex()
                    .gap_2()
                    .cursor_pointer()
                    .type_style(typography.sm())
                    .child(
                        div()
                            .text_color(colors.accent_text)
                            .child(link.name.clone()),
                    )
                    .child(
                        div()
                            .text_color(colors.text_tertiary)
                            .child(link.about.clone()),
                    )
                    .on_click(move |_, _, cx| crate::github_status::open_web(&url, cx))
            });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "issue-template".into())
                        .flex()
                        .child(select.selected(selected).on_select(
                            move |index, window, cx| {
                                if let Some(choice) = choices.get(index).copied() {
                                    let _ =
                                        view.update(cx, |view, cx| view.choose(choice, window, cx));
                                }
                            },
                        )),
                )
                // The template's description, whole, on its own line under the select
                // (beside it, it was cut off).
                .children(about.map(|about| {
                    div()
                        .debug_selector(|| "issue-template-about".into())
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child(about)
                }))
                .children(links)
                .into_any_element(),
        )
    }

    fn render_body_editor(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        let editor = if self.preview {
            div()
                .debug_selector(|| "issue-create-preview".into())
                .min_h(metrics::CREATE_PULL_BODY_HEIGHT)
                .child(MarkdownView::new(
                    "issue-create-preview",
                    self.rendered.clone(),
                ))
                .into_any_element()
        } else {
            self.body.clone().into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Segmented::new("issue-create-mode")
                    .segment("Write")
                    .segment("Preview")
                    .selected(usize::from(self.preview))
                    .on_select(move |index, _, cx| {
                        let _ = view.update(cx, |view, cx| view.set_preview(index == 1, cx));
                    }),
            )
            .child(editor)
            .into_any_element()
    }

    fn render_fields(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some(TemplateContent::Form { elements }) =
            self.template().map(|template| &template.content)
        else {
            return div().into_any_element();
        };
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let template = self.template().map(|template| template.filename.clone());
        let mut column = div().flex().flex_col().gap_5();
        for (index, (element, field)) in elements.iter().zip(&self.fields).enumerate() {
            let common = match element {
                FormElement::Markdown { .. } => None,
                FormElement::Input(field) | FormElement::Textarea { field, .. } => {
                    Some(&field.common)
                }
                FormElement::Dropdown { common, .. }
                | FormElement::Checkboxes { common, .. }
                | FormElement::Upload { common } => Some(common),
            };
            let heading = common.map(|common| {
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(common.label.clone())
                            .when(common.required, |label| {
                                label.child(div().text_color(colors.danger).child("*"))
                            }),
                    )
                    .when(!common.description.is_empty(), |heading| {
                        heading.child(
                            div()
                                .type_style(typography.sm())
                                .text_color(colors.text_secondary)
                                .child(common.description.clone()),
                        )
                    })
            });
            let control: AnyElement = match (element, field) {
                (_, Field::Markdown(rendered)) => {
                    MarkdownView::new(("issue-form-markdown", index), rendered.clone())
                        .into_any_element()
                }
                (_, Field::Text(input)) => input.clone().into_any_element(),
                (_, Field::Area(area)) => area.clone().into_any_element(),
                (
                    FormElement::Dropdown {
                        options, multiple, ..
                    },
                    Field::Choice(chosen),
                ) => Self::render_dropdown(index, options, *multiple, chosen, cx),
                (FormElement::Checkboxes { options, .. }, Field::Checks(checked)) => {
                    let view = cx.entity().downgrade();
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .children(options.iter().enumerate().map(|(option, choice)| {
                            let ticked = checked.get(option).copied().unwrap_or(false);
                            let view = view.clone();
                            let label = if choice.required {
                                format!("{} *", choice.label)
                            } else {
                                choice.label.clone()
                            };
                            Checkbox::new(("issue-form-check", index * 100 + option), ticked)
                                .label(label)
                                .on_change(move |state, _, cx| {
                                    let _ = view.update(cx, |view, cx| {
                                        if let Some(Field::Checks(checked)) =
                                            view.fields.get_mut(index)
                                            && let Some(slot) = checked.get_mut(option)
                                        {
                                            *slot = state == CheckState::Checked;
                                        }
                                        view.clear_error(cx);
                                        cx.notify();
                                    });
                                })
                        }))
                        .into_any_element()
                }
                (_, Field::Upload) => {
                    let url = new_issue_url(&self.repo, template.as_deref());
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child("Attach files on GitHub after creating the issue.")
                        .when(common.is_some_and(|common| common.required), |note| {
                            note.child(
                                Button::new(("issue-form-upload", index), "Continue on GitHub")
                                    .size(ButtonSize::Sm)
                                    .on_click(move |_, _, cx| {
                                        crate::github_status::open_web(&url, cx);
                                    }),
                            )
                        })
                        .into_any_element()
                }
                _ => div().into_any_element(),
            };
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(heading)
                    .child(control),
            );
        }
        column.into_any_element()
    }

    fn render_dropdown(
        index: usize,
        options: &[String],
        multiple: bool,
        chosen: &[usize],
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let view = cx.entity().downgrade();
        if multiple {
            return div()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(options.iter().enumerate().map(|(option, label)| {
                    let view = view.clone();
                    Checkbox::new(
                        ("issue-form-option", index * 100 + option),
                        chosen.contains(&option),
                    )
                    .label(label.clone())
                    .on_change(move |state, _, cx| {
                        let _ = view.update(cx, |view, cx| {
                            if let Some(Field::Choice(chosen)) = view.fields.get_mut(index) {
                                chosen.retain(|candidate| *candidate != option);
                                if state == CheckState::Checked {
                                    chosen.push(option);
                                    chosen.sort_unstable();
                                }
                            }
                            view.clear_error(cx);
                            cx.notify();
                        });
                    })
                }))
                .into_any_element();
        }
        options
            .iter()
            .fold(
                Select::new(("issue-form-select", index)),
                |select, option| select.option(option.clone()),
            )
            .placeholder("Choose one")
            .selected(chosen.first().copied())
            .on_select(move |option, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    if let Some(Field::Choice(chosen)) = view.fields.get_mut(index) {
                        *chosen = vec![option];
                    }
                    view.clear_error(cx);
                    cx.notify();
                });
            })
            .into_any_element()
    }

    /// Opens the labels (`labels`) or assignees picker, or closes it when it is the one open.
    fn toggle_picker(&mut self, labels: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        let open_is_labels = self
            .picker
            .as_ref()
            .map(|(picker, _)| matches!(picker, Picker::Labels(_)));
        self.picker = None;
        if open_is_labels == Some(labels) {
            cx.notify();
            return;
        }
        let repo = self.repo.clone();
        let picker = if labels {
            let selected = self.labels.clone();
            let picker = cx.new(|cx| LabelPicker::new(repo, selected, window, cx));
            let subscription =
                cx.subscribe_in(&picker, window, |this, _, event, _, cx| match event {
                    LabelPickerEvent::Added(label) => {
                        if !this.labels.iter().any(|known| known.name == label.name) {
                            this.labels.push(label.clone());
                        }
                        cx.notify();
                    }
                    LabelPickerEvent::Removed(label) => {
                        this.labels.retain(|known| known.name != label.name);
                        cx.notify();
                    }
                    LabelPickerEvent::Dismissed => {
                        this.picker = None;
                        cx.notify();
                    }
                });
            picker.focus_handle(cx).focus(window, cx);
            (Picker::Labels(picker), subscription)
        } else {
            let selected = self.assignees.clone();
            let picker =
                cx.new(|cx| PeoplePicker::new(repo, "Assign people", selected, window, cx));
            let subscription =
                cx.subscribe_in(&picker, window, |this, _, event, _, cx| match event {
                    PeoplePickerEvent::Added(actor) => {
                        if !this
                            .assignees
                            .iter()
                            .any(|known| known.login == actor.login)
                        {
                            this.assignees.push(actor.clone());
                        }
                        cx.notify();
                    }
                    PeoplePickerEvent::Removed(actor) => {
                        this.assignees.retain(|known| known.login != actor.login);
                        cx.notify();
                    }
                    PeoplePickerEvent::Dismissed => {
                        this.picker = None;
                        cx.notify();
                    }
                });
            picker.focus_handle(cx).focus(window, cx);
            (Picker::Assignees(picker), subscription)
        };
        self.picker = Some(picker);
        cx.notify();
    }

    fn render_metadata(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let none = |text: &'static str| {
            div()
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .child(text)
                .into_any_element()
        };
        let labels = if self.labels.is_empty() {
            none("None yet")
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(self.labels.iter().map(|label| {
                    if label.color.is_empty() {
                        LabelChip::new(label.name.clone(), colors.text_tertiary).into_any_element()
                    } else {
                        lycoris_ui::github::LabelChip::new(label.name.clone(), &label.color)
                            .into_any_element()
                    }
                }))
                .into_any_element()
        };
        let assignees = if self.assignees.is_empty() {
            none("No one")
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .type_style(typography.sm())
                .text_color(colors.text_primary)
                .children(
                    self.assignees
                        .iter()
                        .map(|actor| div().child(actor.login.clone())),
                )
                .into_any_element()
        };
        let (labels_popover, assignees_popover) = match &self.picker {
            Some((Picker::Labels(picker), _)) => (Some(picker.clone().into_any_element()), None),
            Some((Picker::Assignees(picker), _)) => (None, Some(picker.clone().into_any_element())),
            None => (None, None),
        };
        let mut labels = MetaSection::new("issue-create-labels", "Labels").child(labels);
        let mut assignees =
            MetaSection::new("issue-create-assignees", "Assignees").child(assignees);
        if self.can_write {
            let entity = cx.entity();
            labels = labels
                .on_edit(move |window, cx| {
                    entity.update(cx, |this, cx| this.toggle_picker(true, window, cx));
                })
                .popover(labels_popover);
            let entity = cx.entity();
            assignees = assignees
                .on_edit(move |window, cx| {
                    entity.update(cx, |this, cx| this.toggle_picker(false, window, cx));
                })
                .popover(assignees_popover);
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_4()
            .w(metrics::CONVERSATION_SIDEBAR_WIDTH)
            .child(labels)
            .child(assignees)
    }
}

/// The text a field starts with.
fn text_value(value: Option<&FieldValue>) -> String {
    match value {
        Some(FieldValue::Text(text)) => text.clone(),
        _ => String::new(),
    }
}

impl Focusable for IssueCreateView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.title.focus_handle(cx)
    }
}

impl Render for IssueCreateView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let loading = matches!(self.templates, Templates::Loading);
        // The title is there from the start, so typing can begin while the templates load
        // (and the focus it holds stays in the sheet).
        let loading_line = loading.then(|| {
            div()
                .debug_selector(|| "issue-create-loading".into())
                .flex()
                .items_center()
                .gap_2()
                .text_color(colors.text_secondary)
                .child(Spinner::new("issue-create-spinner"))
                .child("Reading the repository's issue templates…")
        });
        let body = (!loading).then(|| {
            if self.uses_body() {
                self.render_body_editor(cx)
            } else {
                self.render_fields(cx)
            }
        });
        let main = div()
            .flex()
            .flex_col()
            .gap_4()
            .children(if loading {
                None
            } else {
                self.render_template_select(cx)
            })
            .child(
                div()
                    .debug_selector(|| "issue-create-title".into())
                    .pb_2()
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .child(self.title.clone()),
            )
            .children(loading_line)
            .children(body)
            .children(self.error.clone().map(|error| {
                div()
                    .debug_selector(|| "issue-create-error".into())
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(error)
            }));
        div()
            .id("issue-create")
            .key_context("IssueCreate")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SubmitIssue, window, cx| this.submit(window, cx)))
            .on_action(cx.listener(|this, _: &Back, _, cx| this.escape(cx)))
            .flex()
            .flex_col()
            .size_full()
            .child(self.render_header(cx))
            .child(
                div()
                    .id("issue-create-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .gap_8()
                            .p_6()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .max_w(metrics::CONVERSATION_WIDTH)
                                    .child(main),
                            )
                            .child(self.render_metadata(cx)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::{IssueTemplates, TemplateFile};
    use lycoris_state::WriteError;

    use super::{Choice, choices, create_error};

    fn templates(config: &str) -> IssueTemplates {
        IssueTemplates::parse(vec![
            TemplateFile {
                filename: "bug.yml".to_owned(),
                text: "name: Bug\ndescription: A bug\nbody:\n  - type: textarea\n    attributes:\n      label: What happened?\n".to_owned(),
            },
            TemplateFile {
                filename: "config.yml".to_owned(),
                text: config.to_owned(),
            },
        ])
    }

    #[test]
    fn blank_issues_turned_off_leave_only_templates_except_for_writers() {
        let off = templates("blank_issues_enabled: false\n");
        assert_eq!(choices(&off, false), [Choice::Template(0)]);
        assert_eq!(choices(&off, true), [Choice::Template(0), Choice::Blank]);
        let on = templates("blank_issues_enabled: true\n");
        assert_eq!(choices(&on, false), [Choice::Template(0), Choice::Blank]);
        assert_eq!(choices(&IssueTemplates::default(), false), [Choice::Blank]);
    }

    #[test]
    fn a_gone_answer_says_issues_are_off() {
        assert_eq!(
            create_error(&WriteError::Gone),
            "Issues are turned off for this repository."
        );
        assert_eq!(
            create_error(&WriteError::Offline),
            "Couldn't reach GitHub. Nothing was sent."
        );
    }
}
