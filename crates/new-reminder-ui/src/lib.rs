//! The new reminder and edit task windows: a form for a task's title, notes, due date,
//! priority, repeat, project, labels and whether it is a favourite and, when editing,
//! done. "Today" and "Tomorrow" buttons set the due date to 06:00 on that day.
//!
//! It never talks to the server. The app fills in the projects and labels with
//! [`NewReminderView::set_options`] (and, when editing, the task with
//! [`NewReminderView::set_draft`]), then saves when the view reports
//! [`NewReminderEvent::Create`] or [`NewReminderEvent::Save`], answering with
//! [`NewReminderView::set_error`] if that fails. Cmd/Ctrl+Enter (or Enter in the title)
//! submits; Escape cancels.

mod choice;
mod label_chip;

use std::collections::BTreeSet;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _, Toggle, ToggleVariants as _};
use gpui_kit::component::date_picker::{DatePicker, DatePickerState, DateTime as PickedDateTime};
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::select::{SearchableVec, Select, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::time_field::TimePrecision;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IndexPath, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, EventEmitter,
    Focusable as _, FontWeight, InteractiveElement as _, IntoElement, KeyBinding,
    KeyBindingContextPredicate, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, WindowOptions, div,
    px,
};
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _};
use new_reminder::{Draft, Options, RepeatChoice};
use reminders::Priority;

use choice::Choice;
use label_chip::LabelChip;

const CONTEXT: &str = "NewReminder";

/// The notes box's least height; it grows past this to fill the window.
const NOTES_MIN_HEIGHT: f32 = 160.;

/// The hour the "Today" and "Tomorrow" buttons make a reminder due.
const QUICK_DUE_HOUR: i8 = 6;

gpui_kit::actions!(new_reminder, [Create, Cancel]);

/// Register the window's key bindings. Call once at startup.
pub fn init(cx: &mut App) {
    // Enter creates from the title field (see `NewReminderView::new`), not everywhere:
    // the notes field needs it for new lines.
    cx.bind_keys([KeyBinding::new("escape", Cancel, Some(CONTEXT))]);
    let context = KeyBindingContextPredicate::parse(CONTEXT).ok().map(Rc::new);
    match KeyBinding::load(
        "secondary-enter",
        Box::new(Create),
        context,
        false,
        None,
        cx,
    ) {
        Ok(binding) => cx.bind_keys([binding]),
        Err(err) => log::error!("invalid create reminder key binding: {err}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewReminderEvent {
    /// The user asked to create this reminder; it has a title and a project.
    Create(Draft),
    /// The user asked to save their changes to the task being edited.
    Save(Draft),
    /// The user closed the form without creating anything.
    Cancel,
}

type ChoiceSelect = SelectState<SearchableVec<Choice>>;

/// What the form is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    New,
    Edit,
}

/// The `level` standing for no priority in the priority select.
const NO_PRIORITY: i64 = 0;

/// The form. Projects and labels stay empty, and submitting disabled, until
/// [`Self::set_options`] is called (and, when editing, [`Self::set_draft`]).
#[expect(
    clippy::struct_excessive_bools,
    reason = "a form field's value and independent loading and saving states"
)]
pub struct NewReminderView {
    mode: Mode,
    /// What the repeat select offers, by item id.
    repeat_choices: Vec<RepeatChoice>,
    /// Editing: the task has been filled in.
    has_draft: bool,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    due: Entity<DatePickerState>,
    priority: Entity<ChoiceSelect>,
    repeat: Entity<ChoiceSelect>,
    project: Entity<ChoiceSelect>,
    labels: Vec<LabelChip>,
    selected_labels: BTreeSet<i64>,
    favorite: bool,
    /// Editing: the task is done.
    done: bool,
    /// The projects and labels have arrived.
    loaded: bool,
    saving: bool,
    error: Option<SharedString>,
    _title_events: Subscription,
}

impl EventEmitter<NewReminderEvent> for NewReminderView {}

impl NewReminderView {
    /// An empty form due at `now` (in the user's time zone), with low priority.
    pub fn new(now: DateTime, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(Mode::New, &Draft::new(now, None), window, cx)
    }

    /// A form for editing a task, empty until [`Self::set_draft`] fills it in.
    pub fn edit(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let empty = Draft {
            due: None,
            ..Draft::new(DateTime::default(), None)
        };
        Self::build(Mode::Edit, &empty, window, cx)
    }

    fn build(mode: Mode, defaults: &Draft, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("What to be reminded of"));
        let body = cx.new(|cx| TextareaState::new(window, cx).placeholder("Notes"));
        let due = cx.new(|cx| {
            let mut state = DatePickerState::new(window, cx).time_precision(TimePrecision::Minute);
            if let Some(due) = defaults.due {
                state.set_date_time(to_minute(due), window, cx);
            }
            state
        });
        let priorities: Vec<Choice> = Priority::ALL
            .iter()
            .map(|priority| Choice::new(priority.level(), priority.label()))
            .chain([Choice::new(NO_PRIORITY, "No priority")])
            .collect();
        let level = defaults.priority.map_or(NO_PRIORITY, Priority::level);
        let selected = priorities.iter().position(|choice| choice.id == level);
        let priority = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(priorities),
                selected.map(IndexPath::new),
                window,
                cx,
            )
        });
        let repeat_choices = RepeatChoice::ALL.to_vec();
        let never = repeat_choices.iter().position(|r| *r == defaults.repeat);
        let repeat = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(repeat_items(&repeat_choices)),
                never.map(IndexPath::new),
                window,
                cx,
            )
        });
        let project = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
        });
        title.read(cx).focus_handle(cx).focus(window, cx);
        let title_events = cx.subscribe(&title, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(cx);
            }
        });
        Self {
            mode,
            repeat_choices,
            has_draft: mode == Mode::New,
            title,
            body,
            due,
            priority,
            repeat,
            project,
            labels: Vec::new(),
            selected_labels: BTreeSet::new(),
            favorite: defaults.favorite,
            done: defaults.done,
            loaded: false,
            saving: false,
            error: None,
            _title_events: title_events,
        }
    }

    /// Offer `options`' projects and labels, selecting the default project.
    pub fn set_options(&mut self, options: &Options, window: &mut Window, cx: &mut Context<Self>) {
        let projects: Vec<Choice> = options
            .projects
            .iter()
            .map(|project| Choice::new(project.id, project.title.clone()))
            .collect();
        let selected = match self.mode {
            Mode::New => options.default_project_id,
            // Keep the task's project if it was filled in first.
            Mode::Edit => self.project.read(cx).selected_value().copied(),
        };
        self.project.update(cx, |select, cx| {
            select.set_items(SearchableVec::new(projects), window, cx);
            if let Some(id) = selected {
                select.set_selected_value(&id, window, cx);
            }
        });
        self.labels = options
            .labels
            .iter()
            .map(|label| LabelChip {
                id: label.id,
                title: label.title.clone().into(),
                rgb: label.rgb(),
            })
            .collect();
        self.selected_labels
            .retain(|id| options.labels.iter().any(|label| label.id == *id));
        self.loaded = true;
        if options.projects.is_empty() {
            self.error = Some("Create a project in Vikunja first.".into());
        }
        cx.notify();
    }

    /// Fill the form in with `draft`, e.g. the task being edited. Call after
    /// [`Self::set_options`], so its project and labels are listed.
    pub fn set_draft(&mut self, draft: &Draft, window: &mut Window, cx: &mut Context<Self>) {
        let title = SharedString::from(draft.title.clone());
        self.title
            .update(cx, |input, cx| input.set_value(title, window, cx));
        let body = SharedString::from(draft.body.clone());
        self.body
            .update(cx, |input, cx| input.set_value(body, window, cx));
        let due = draft.due.map(to_minute);
        self.due.update(cx, |picker, cx| {
            picker.set_date_time(PickedDateTime::Single(due), window, cx);
        });
        let level = draft.priority.map_or(NO_PRIORITY, Priority::level);
        self.priority.update(cx, |select, cx| {
            select.set_selected_value(&level, window, cx);
        });

        let mut choices = RepeatChoice::ALL.to_vec();
        if !choices.contains(&draft.repeat) {
            choices.push(draft.repeat);
        }
        let selected = choices.iter().position(|choice| *choice == draft.repeat);
        let items = repeat_items(&choices);
        self.repeat_choices = choices;
        self.repeat.update(cx, |select, cx| {
            select.set_items(SearchableVec::new(items), window, cx);
            select.set_selected_index(selected.map(IndexPath::new), window, cx);
        });
        if let Some(project_id) = draft.project_id {
            self.project.update(cx, |select, cx| {
                select.set_selected_value(&project_id, window, cx);
            });
        }
        self.selected_labels = draft.label_ids.iter().copied().collect();
        self.favorite = draft.favorite;
        self.done = draft.done;
        self.has_draft = true;
        cx.notify();
    }

    /// Show why the projects and labels couldn't be loaded.
    pub fn set_load_error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(message.into());
        cx.notify();
    }

    /// Show why creating failed; the form keeps what was entered.
    pub fn set_error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.saving = false;
        self.error = Some(message.into());
        cx.notify();
    }

    /// What the form holds now.
    pub fn draft(&self, cx: &App) -> Draft {
        let repeat = self
            .repeat
            .read(cx)
            .selected_value()
            .and_then(|&ix| usize::try_from(ix).ok())
            .and_then(|ix| self.repeat_choices.get(ix).copied())
            .unwrap_or_default();
        let priority = self
            .priority
            .read(cx)
            .selected_value()
            .and_then(|&level| Priority::from_level(level));
        let due = match self.due.read(cx).date_time() {
            PickedDateTime::Single(due) => due.map(to_minute),
            PickedDateTime::Range(..) => None,
        };
        Draft {
            title: self.title.read(cx).value().to_string(),
            body: self.body.read(cx).value().to_string(),
            due,
            priority,
            repeat,
            label_ids: self.selected_labels.iter().copied().collect(),
            project_id: self.project.read(cx).selected_value().copied(),
            favorite: self.favorite,
            done: self.done,
        }
    }

    /// The form can be submitted: everything it needs has arrived.
    fn ready(&self) -> bool {
        self.loaded && self.has_draft
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.saving || !self.ready() {
            return;
        }
        let draft = self.draft(cx);
        if let Err(invalid) = draft.to_task(&TimeZone::system()) {
            self.error = Some(invalid.message().into());
            cx.notify();
            return;
        }
        self.saving = true;
        self.error = None;
        cx.notify();
        cx.emit(match self.mode {
            Mode::New => NewReminderEvent::Create(draft),
            Mode::Edit => NewReminderEvent::Save(draft),
        });
    }

    fn on_create(&mut self, _: &Create, _: &mut Window, cx: &mut Context<Self>) {
        self.submit(cx);
    }

    /// Close without creating, unless a reminder is being created: closing then would
    /// hide whether it worked.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.saving {
            cx.emit(NewReminderEvent::Cancel);
        }
    }

    fn on_cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel(cx);
    }

    fn set_favorite(&mut self, favorite: bool, cx: &mut Context<Self>) {
        if self.favorite != favorite {
            self.favorite = favorite;
            cx.notify();
        }
    }

    fn set_done(&mut self, done: bool, cx: &mut Context<Self>) {
        if self.done != done {
            self.done = done;
            cx.notify();
        }
    }

    /// Make the reminder due `days` after today, at [`QUICK_DUE_HOUR`].
    fn set_due_in(&mut self, days: i64, window: &mut Window, cx: &mut Context<Self>) {
        // Read the clock now: the window may have been open since an earlier day.
        let due = quick_due(today(), days);
        self.due.update(cx, |picker, cx| {
            picker.set_date_time(PickedDateTime::Single(Some(due)), window, cx);
        });
    }

    fn toggle_label(&mut self, label_id: i64, cx: &mut Context<Self>) {
        if !self.selected_labels.remove(&label_id) {
            self.selected_labels.insert(label_id);
        }
        cx.notify();
    }

    fn render_labels(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.labels.is_empty() {
            let text = if self.loaded {
                "No labels yet."
            } else {
                "Loading…"
            };
            return div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text)
                .into_any_element();
        }
        h_flex()
            .id("new-reminder-labels")
            .role(Role::Group)
            .aria_label("Labels")
            .flex_wrap()
            .gap_1()
            .children(self.labels.iter().enumerate().map(|(ix, label)| {
                let id = label.id;
                let checked = self.selected_labels.contains(&id);
                Toggle::new(("new-reminder-label", ix))
                    .ghost()
                    .small()
                    .px_0p5()
                    .checked(checked)
                    .tooltip(format!("Label {}", label.title))
                    .child(label.render(checked, cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_label(id, cx)))
            }))
            .test_support()
            .into_any_element()
    }
}

impl NewReminderView {
    /// The due date picker, followed by the "Today" and "Tomorrow" shortcuts.
    fn render_due(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shortcuts = [
            ("new-reminder-due-today", "Today", "Due today", 0),
            ("new-reminder-due-tomorrow", "Tomorrow", "Due tomorrow", 1),
        ]
        .map(|(id, label, name, days)| {
            Button::new(id)
                .outline()
                .label(label)
                .accessibility_label(name)
                .tooltip(format!("{name} at {QUICK_DUE_HOUR:02}:00"))
                // Until the task being edited arrives, it would overwrite the choice.
                .disabled(!self.has_draft)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.set_due_in(days, window, cx)),
                )
        });
        h_flex()
            .gap_2()
            .child(
                // The picker has no accessible name of its own.
                div()
                    .id("new-reminder-due")
                    .role(Role::Group)
                    .aria_label("Due date")
                    .flex_1()
                    .min_w_0()
                    .child(
                        DatePicker::new(&self.due)
                            .placeholder("No due date")
                            .cleanable(true),
                    )
                    .test_support(),
            )
            .children(shortcuts)
    }

    /// The notes field, laid out like a form field: its label, the box and a hint. The
    /// box takes the room the other fields leave, down to [`NOTES_MIN_HEIGHT`]; below
    /// that the fields scroll.
    fn render_notes(&self, cx: &App) -> impl IntoElement {
        v_flex()
            .id("new-reminder-notes")
            .flex_1()
            .gap_0p5()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Notes"),
            )
            .child(
                // The box takes its height from the room left; the textarea fills it from
                // an absolutely placed layer, which gives the textarea a definite height
                // for its editor to fill.
                div().relative().flex_1().min_h(px(NOTES_MIN_HEIGHT)).child(
                    div()
                        .absolute()
                        .inset_0()
                        .child(Textarea::new(&self.body).size_full().aria_label("Notes")),
                ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Supports Markdown."),
            )
    }
}

/// The repeat select's items; each one's id is its index in `choices`.
fn repeat_items(choices: &[RepeatChoice]) -> Vec<Choice> {
    choices
        .iter()
        .enumerate()
        .map(|(ix, repeat)| Choice::new(index_id(ix), repeat.label()))
        .collect()
}

/// A select's id for the item at `ix`.
fn index_id(ix: usize) -> i64 {
    i64::try_from(ix).unwrap_or(i64::MAX)
}

/// Today in the user's time zone.
fn today() -> Date {
    Timestamp::now()
        .to_zoned_datetime(TimeZone::system())
        .date()
}

/// [`QUICK_DUE_HOUR`] on the day `days` after `today`.
fn quick_due(today: Date, days: i64) -> DateTime {
    today
        .saturating_add(days.days())
        .at(QUICK_DUE_HOUR, 0, 0, 0)
}

/// `at` without seconds, matching the picker's minute precision.
fn to_minute(at: DateTime) -> DateTime {
    at.date().at(at.hour(), at.minute(), 0, 0)
}

impl Render for NewReminderView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let labels = self.render_labels(cx);
        let due = self.render_due(cx);
        let ready = self.ready();
        // A new reminder is never done already.
        let done = (self.mode == Mode::Edit).then(|| {
            field().label("Status").child(
                Switch::new("edit-task-done")
                    .checked(self.done)
                    .label("Done")
                    .accessibility_label("Done")
                    // Until the task arrives, it would overwrite the choice.
                    .disabled(!self.has_draft)
                    .on_change(cx.listener(|this, on: &bool, _, cx| this.set_done(*on, cx))),
            )
        });
        let (heading, submit, submitting, submit_name) = match self.mode {
            Mode::New => (
                "New Reminder",
                "Create Reminder",
                "Creating…",
                "Create reminder",
            ),
            Mode::Edit => ("Edit Task", "Save Changes", "Saving…", "Save changes"),
        };
        let theme = cx.theme();
        let error = self.error.clone().map(|message| {
            // `Alert` has no accessible name of its own; announce the message.
            div()
                .id("new-reminder-error")
                .role(Role::Alert)
                .aria_label(message.clone())
                .child(Alert::error("new-reminder-error-alert", message))
                .test_support()
        });
        v_flex()
            .id("new-reminder")
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::on_create))
            .on_action(cx.listener(Self::on_cancel))
            .size_full()
            .gap_4()
            .p_6()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .children(error)
            .child(
                // Room for the focus rings drawn outside the fields, which the scroll
                // area would otherwise clip; the negative margin keeps the fields
                // aligned with the heading and buttons.
                div()
                    .id("new-reminder-fields")
                    .flex_1()
                    .min_h_0()
                    .m_neg_1()
                    .p_1()
                    .overflow_y_scroll()
                    .child(
                        // The notes sit between two forms rather than in one: a form lays
                        // its fields out in a grid, which can't give one field more room.
                        // At least as tall as the scroll area, so the notes can grow into
                        // whatever room the other fields leave.
                        v_flex()
                            .min_h_full()
                            .gap_2()
                            .child(
                                v_form().child(
                                    field().label("Title").required(true).child(
                                        Input::new(&self.title)
                                            .id("new-reminder-title")
                                            .aria_label("Title"),
                                    ),
                                ),
                            )
                            .child(self.render_notes(cx))
                            .child(
                                v_form()
                                    .child(field().label("Due").child(due))
                                    .child(
                                        field().label("Priority").child(
                                            Select::new(&self.priority)
                                                .id("new-reminder-priority")
                                                .accessibility_label("Priority"),
                                        ),
                                    )
                                    .child(
                                        field().label("Repeat").child(
                                            Select::new(&self.repeat)
                                                .id("new-reminder-repeat")
                                                .accessibility_label("Repeat"),
                                        ),
                                    )
                                    .child(
                                        field().label("Project").required(true).child(
                                            Select::new(&self.project)
                                                .id("new-reminder-project")
                                                .accessibility_label("Project")
                                                .placeholder(if ready {
                                                    "Choose a project"
                                                } else {
                                                    "Loading…"
                                                })
                                                .disabled(!ready),
                                        ),
                                    )
                                    .child(field().label("Labels").child(labels))
                                    .children(done)
                                    .child(
                                        field().label("Favorite").child(
                                            Switch::new("new-reminder-favorite")
                                                .checked(self.favorite)
                                                .label("Add to favorites")
                                                .accessibility_label("Add to favorites")
                                                .on_change(cx.listener(
                                                    |this, on: &bool, _, cx| {
                                                        this.set_favorite(*on, cx);
                                                    },
                                                )),
                                        ),
                                    ),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cancel-new-reminder")
                            .outline()
                            .label("Cancel")
                            .accessibility_label("Cancel")
                            .disabled(self.saving)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        Button::new("create-reminder")
                            .primary()
                            .label(if self.saving { submitting } else { submit })
                            .accessibility_label(submit_name)
                            .tooltip_with_action(submit_name, &Create, Some(CONTEXT))
                            .loading(self.saving)
                            .disabled(self.saving || !ready)
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
            .test_support()
    }
}

/// Open an edit task window; fill it in with [`NewReminderView::set_options`] and
/// [`NewReminderView::set_draft`].
pub fn open_edit(
    options: WindowOptions,
    cx: &mut App,
) -> Task<gpui_kit::Result<(AnyWindowHandle, Entity<NewReminderView>)>> {
    gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| NewReminderView::edit(window, cx))
    })
}

/// Open a new reminder window due at `now`.
pub fn open(
    options: WindowOptions,
    now: DateTime,
    cx: &mut App,
) -> Task<gpui_kit::Result<(AnyWindowHandle, Entity<NewReminderView>)>> {
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| NewReminderView::new(now, window, cx))
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_kit::TestAppContext;
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
    use new_reminder::ProjectChoice;
    use vikunja::Label;

    use super::*;
    use test_support::open_and_wait;

    fn now() -> DateTime {
        "2026-11-16T09:30".parse().unwrap()
    }

    fn options() -> Options {
        Options {
            projects: vec![
                ProjectChoice {
                    id: 1,
                    title: "Home".into(),
                },
                ProjectChoice {
                    id: 4,
                    title: "Work".into(),
                },
            ],
            labels: vec![
                Label {
                    id: 3,
                    title: "Bills".into(),
                    hex_color: "ff0000".into(),
                },
                Label {
                    id: 5,
                    title: "Errands".into(),
                    hex_color: String::new(),
                },
            ],
            default_project_id: Some(4),
        }
    }

    #[gpui_kit::test]
    fn creates_a_reminder_with_defaults_and_chosen_labels(cx: &mut TestAppContext) {
        let (handle, view) = open_and_wait(cx, |cx| {
            gpui_kit::init(cx);
            init(cx);
            open(WindowOptions::default(), now(), cx)
        });
        let events = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let events = Rc::clone(&events);
            cx.subscribe(&view, move |_, event: &NewReminderEvent, _| {
                events.borrow_mut().push(event.clone());
            })
            .detach();
        });
        let has_label = |cx: &mut TestAppContext, label: &str| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.try_find_by_label(label).is_some()
            })
            .unwrap()
        };

        // Defaults: due now, low priority, not repeating; no project until loaded.
        let draft = cx.update(|cx| view.read(cx).draft(cx));
        assert_eq!(draft.due, Some(now()));
        assert_eq!(draft.priority, Some(Priority::Low));
        assert_eq!(draft.repeat, RepeatChoice::Never);
        assert_eq!(draft.project_id, None);
        assert!(has_label(cx, "Title") && has_label(cx, "Due date"));
        assert!(
            !has_label(cx, "Done"),
            "only a task being edited can be done"
        );

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.set_options(&options(), window, cx));
        })
        .unwrap();
        assert_eq!(cx.update(|cx| view.read(cx).draft(cx).project_id), Some(4));
        assert!(has_label(cx, "Label Bills") && has_label(cx, "Label Errands"));

        // Creating without a title says what's missing.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("create-reminder", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(has_label(cx, "Enter a title."));
        assert!(events.borrow().is_empty());

        let title = SharedString::from("Pay rent");
        cx.update_window(handle, |_, window, cx| {
            let input = view.read(cx).title.clone();
            input.update(cx, |input, cx| input.set_value(title, window, cx));
            window.render_frame(cx);
            window.click(("new-reminder-label", 0_usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.key_down("secondary-enter", false, cx);
        })
        .unwrap();
        cx.run_until_parked();
        let events = events.borrow();
        let [NewReminderEvent::Create(draft)] = events.as_slice() else {
            panic!("expected one create, got {events:?}");
        };
        assert_eq!(draft.title, "Pay rent");
        assert_eq!(draft.label_ids, [3]);
        assert_eq!(draft.project_id, Some(4));
        assert_eq!(draft.due, Some(now()));
        drop(events);
        assert!(has_label(cx, "Create reminder"));
        assert!(cx.update(|cx| view.read(cx).saving));

        // A failed create shows why and allows another try.
        cx.update(|cx| view.update(cx, |view, cx| view.set_error("Server unavailable", cx)));
        assert!(has_label(cx, "Server unavailable"));
        assert!(!cx.update(|cx| view.read(cx).saving));
    }

    /// The notes box fills the room the other fields leave, never shrinking below its
    /// least height or pushing the fields and buttons out of the window.
    #[gpui_kit::test]
    fn notes_grow_to_fill_the_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            init(cx);
        });
        // The notes, the last field's (the favourite switch) and create button's bounds, and the window's height.
        let layout = |cx: &mut TestAppContext, height: f32| {
            let (handle, view) = open_and_wait(cx, |cx| {
                let bounds =
                    gpui_kit::Bounds::centered(None, gpui_kit::size(px(520.), px(height)), cx);
                let options = WindowOptions {
                    window_bounds: Some(gpui_kit::WindowBounds::Windowed(bounds)),
                    ..WindowOptions::default()
                };
                open(options, now(), cx)
            });
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| view.set_options(&options(), window, cx));
                window.render_frame(cx);
                (
                    window.find_by_label("Notes").bounds(),
                    window.find_by_label("Add to favorites").bounds(),
                    window.find_by_label("Create reminder").bounds(),
                    window.viewport_size().height,
                )
            })
            .unwrap()
        };

        let (short, _, create, viewport) = layout(cx, 400.);
        // The labelled editor sits inside the box's 1px border.
        assert!(short.size.height >= px(NOTES_MIN_HEIGHT - 2.), "{short:?}");
        assert!(create.bottom() <= viewport, "{create:?} in {viewport:?}");

        let (tall, last, create, viewport) = layout(cx, 1000.);
        assert!(tall.size.height > short.size.height + px(100.), "{tall:?}");
        // The fields after the notes stay below them, just above the buttons: the notes
        // took the spare room.
        assert!(last.top() >= tall.bottom(), "{last:?} after {tall:?}");
        assert!(last.bottom() <= create.top(), "{last:?} before {create:?}");
        assert!(
            create.top() - last.bottom() < px(40.),
            "{last:?} far above {create:?}"
        );
        assert!(create.bottom() <= viewport, "{create:?} in {viewport:?}");
    }

    #[gpui_kit::test]
    fn escape_cancels(cx: &mut TestAppContext) {
        let (handle, view) = open_and_wait(cx, |cx| {
            gpui_kit::init(cx);
            init(cx);
            open(WindowOptions::default(), now(), cx)
        });
        let cancelled = Rc::new(RefCell::new(false));
        cx.update(|cx| {
            let cancelled = Rc::clone(&cancelled);
            cx.subscribe(&view, move |_, event: &NewReminderEvent, _| {
                *cancelled.borrow_mut() = *event == NewReminderEvent::Cancel;
            })
            .detach();
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.key_down("escape", false, cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(*cancelled.borrow());
    }

    #[gpui_kit::test]
    fn enter_in_notes_adds_a_line_instead_of_creating(cx: &mut TestAppContext) {
        let (handle, view) = open_and_wait(cx, |cx| {
            gpui_kit::init(cx);
            init(cx);
            open(WindowOptions::default(), now(), cx)
        });
        let created = Rc::new(RefCell::new(false));
        cx.update(|cx| {
            let created = Rc::clone(&created);
            cx.subscribe(&view, move |_, event: &NewReminderEvent, _| {
                *created.borrow_mut() |= matches!(event, NewReminderEvent::Create(_));
            })
            .detach();
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.set_options(&options(), window, cx);
                view.title
                    .update(cx, |title, cx| title.set_value("Pay rent", window, cx));
            });
            let notes = view.read(cx).body.read(cx).focus_handle(cx);
            notes.focus(window, cx);
            window.render_frame(cx);
            window.input("a", cx);
            window.key_down("enter", false, cx);
            window.input("b", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!*created.borrow());
        assert_eq!(cx.update(|cx| view.read(cx).draft(cx).body), "a\nb");
    }

    #[gpui_kit::test]
    fn edits_a_task_and_keeps_what_it_cannot_offer(cx: &mut TestAppContext) {
        let (handle, view) = open_and_wait(cx, |cx| {
            gpui_kit::init(cx);
            init(cx);
            open_edit(WindowOptions::default(), cx)
        });
        let saved = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let saved = Rc::clone(&saved);
            cx.subscribe(&view, move |_, event: &NewReminderEvent, _| {
                saved.borrow_mut().push(event.clone());
            })
            .detach();
        });
        let three_days = RepeatChoice::Other(vikunja::Repeat::Every {
            every_secs: 3 * 86_400,
            from_done: false,
        });
        let task = Draft {
            title: "Pay rent".into(),
            body: "Flat 2\n\nCall first".into(),
            due: None,
            priority: None,
            repeat: three_days,
            label_ids: vec![5],
            project_id: Some(1),
            favorite: true,
            done: false,
        };
        let has_label = |cx: &mut TestAppContext, label: &str| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.try_find_by_label(label).is_some()
            })
            .unwrap()
        };
        assert!(has_label(cx, "Save changes"));

        // Until the task arrives, there's nothing to save.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.set_options(&options(), window, cx));
            window.render_frame(cx);
            window.click("create-reminder", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(saved.borrow().is_empty());

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.set_draft(&task, window, cx));
        })
        .unwrap();
        // The default project doesn't replace the task's, and the odd repeat and missing
        // priority come back as they were.
        assert_eq!(cx.update(|cx| view.read(cx).draft(cx)), task);

        assert!(has_label(cx, "Add to favorites"));

        cx.update_window(handle, |_, window, cx| {
            let title = view.read(cx).title.clone();
            title.update(cx, |title, cx| title.set_value("Pay the rent", window, cx));
            window.render_frame(cx);
            window.click("new-reminder-favorite", cx);
            window.click("edit-task-done", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("create-reminder", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let saved = saved.borrow();
        let [NewReminderEvent::Save(draft)] = saved.as_slice() else {
            panic!("expected one save, got {saved:?}");
        };
        assert_eq!(draft.title, "Pay the rent");
        assert_eq!(draft.repeat, three_days);
        assert!(!draft.favorite, "the switch took it out of the favourites");
        assert!(draft.done, "the switch marked it done");
    }

    #[gpui_kit::test]
    fn today_and_tomorrow_set_the_due_date(cx: &mut TestAppContext) {
        let (handle, view) = open_and_wait(cx, |cx| {
            gpui_kit::init(cx);
            init(cx);
            open(WindowOptions::default(), now(), cx)
        });
        for (button, name, days) in [
            ("new-reminder-due-today", "Due today", 0),
            ("new-reminder-due-tomorrow", "Due tomorrow", 1),
        ] {
            let before = today();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.try_find_by_label(name).is_some());
                window.click(button, cx);
            })
            .unwrap();
            cx.run_until_parked();
            let after = today();
            let due = cx.update(|cx| view.read(cx).draft(cx).due).unwrap();
            // Either side of midnight, should the test run across it.
            assert!(
                [quick_due(before, days), quick_due(after, days)].contains(&due),
                "{name}: {due}"
            );
        }
    }

    #[test]
    fn quick_due_is_six_in_the_morning_across_month_and_year_ends() {
        let new_years_eve = "2026-12-31".parse().unwrap();
        assert_eq!(
            quick_due(new_years_eve, 0),
            "2026-12-31T06:00".parse().unwrap()
        );
        assert_eq!(
            quick_due(new_years_eve, 1),
            "2027-01-01T06:00".parse().unwrap()
        );
    }

    #[test]
    fn truncates_picker_times_to_minutes() {
        assert_eq!(to_minute(now()), now());
        let with_seconds = now().date().at(9, 30, 45, 123);
        assert_eq!(to_minute(with_seconds), now());
    }
}
