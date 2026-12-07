//! Opens a reminders window for a project or filter, and the search window for tasks in
//! every project, and fills them in. Each project or filter gets one window (opening it
//! again brings that window to the front), and a new search reuses the search window.
//!
//! The window's details side panel is a [`ReminderDetailsView`], filled from the tasks
//! loaded for the list. Marking a task done, or adding it to the favourites, from the
//! panel, the list or a task window saves it here. Tasks open in windows of their own
//! through [`task_window`].
//!
//! The favourites window ([`open_favorites`]) lists every starred task; it reloads when
//! a task is starred or unstarred elsewhere.
//!
//! Double-clicking a reminder does what the preferences say (opening its task by default).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, Global, WeakEntity};
use login::Session;
use reminder_details::ReminderDetails;
use reminder_details_ui::{ReminderDetailsEvent, ReminderDetailsView};
use reminders::Reminder;
use reminders::Source;
use reminders_ui::{RemindersEvent, RemindersView};
use vikunja::{Client, Task};

use crate::task_window::{self, SaveTask, TaskChange};

/// What one window has loaded, shared by its list and details panel.
type Tasks = Rc<RefCell<Loaded>>;

/// Tasks by id, and project titles by id for naming each task's project.
#[derive(Default)]
struct Loaded {
    tasks: HashMap<i64, Task>,
    projects: HashMap<i64, String>,
}

impl Loaded {
    /// Details for `reminder`, which must belong to `task`.
    fn details(&self, reminder: &Reminder, task: &Task) -> ReminderDetails {
        let project = self.projects.get(&task.project_id).map(String::as_str);
        ReminderDetails::new(reminder, task, project)
    }
}

/// An open window and what loads it, so opening its source again reuses it instead of
/// piling up windows.
struct Opened {
    handle: AnyWindowHandle,
    view: WeakEntity<RemindersView>,
    load: Rc<Loader>,
}

impl Opened {
    fn source(&self) -> Source {
        self.load.source.borrow().clone()
    }
}

/// The reminders windows (one per project or filter) and the search window.
#[derive(Default)]
struct RemindersWindow {
    browse: Vec<Opened>,
    search: Option<Opened>,
}

impl Global for RemindersWindow {}

/// Runs when the server rejects the session for good.
type OnSessionExpired = Rc<dyn Fn(&mut App)>;

/// Open a window listing the reminders from `source`, or bring its window to the front
/// if one is already open. Each project or filter gets its own window.
///
/// `on_session_expired` runs if the server rejects the session for good.
pub fn open(
    source: &Source,
    session: Arc<Session>,
    on_session_expired: impl Fn(&mut App) + 'static,
    cx: &mut App,
) {
    let windows = &mut cx.default_global::<RemindersWindow>().browse;
    windows.retain(|opened| opened.view.upgrade().is_some());
    let existing = windows
        .iter()
        .find(|opened| opened.source() == *source)
        .map(|opened| opened.handle);
    if let Some(handle) = existing
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }

    let title = source.title();
    let options = crate::app_windows::options(
        crate::app_windows::WindowKind::Reminders,
        title.clone(),
        1200.,
        560.,
        cx,
    );
    let source = source.clone();
    crate::app_windows::open_once(
        crate::app_windows::WindowKind::Reminders,
        source.clone(),
        cx,
        |cx| reminders_ui::open(options, title, None, cx),
        move |handle, view, cx| {
            let opened = fill(
                handle,
                view,
                &source,
                session,
                Rc::new(on_session_expired),
                cx,
            );
            cx.default_global::<RemindersWindow>().browse.push(opened);
        },
        |_, _, _| {},
    );
}

/// Bring the search window forward with the cursor in its search field, opening it
/// empty (waiting for a search) if it isn't open. Does nothing while signed out.
pub fn show_search(cx: &mut App) {
    // Deferred: a key binding's action runs while GPUI is still updating the window it
    // was pressed in, and bringing a window to the front from inside would fail.
    cx.defer(|cx| {
        let focus = |handle: AnyWindowHandle, view: &Entity<RemindersView>, cx: &mut App| {
            handle
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    view.update(cx, |view, cx| view.focus_search(window, cx));
                })
                .inspect_err(|err| log::warn!("couldn't focus the search window: {err:#}"))
                .ok();
        };
        if let Some((handle, view)) = open_search_view(cx) {
            return focus(handle, &view, cx);
        }
        let Some(signed_in) = crate::app_session::get(cx) else {
            return;
        };
        search_then(
            None,
            signed_in.session,
            signed_in.on_session_expired,
            focus,
            cx,
        );
    });
}

/// Open the favourites window, or bring it to the front. Does nothing while signed out.
pub fn open_favorites(cx: &mut App) {
    let Some(signed_in) = crate::app_session::get(cx) else {
        return;
    };
    let expire = signed_in.on_session_expired;
    open(
        &Source::Favorites,
        signed_in.session,
        move |cx| expire(cx),
        cx,
    );
}

/// Reload the open favourites window, except `except` (the window that just saved,
/// which already shows the change), so it lists tasks starred or unstarred elsewhere.
fn reload_favorites(except: &WeakEntity<RemindersView>, cx: &mut App) {
    let loads: Vec<Rc<Loader>> = cx
        .try_global::<RemindersWindow>()
        .into_iter()
        .flat_map(|open| &open.browse)
        .filter(|opened| opened.source() == Source::Favorites && opened.view != *except)
        .filter(|opened| opened.view.upgrade().is_some())
        .map(|opened| Rc::clone(&opened.load))
        .collect();
    for load in loads {
        load.run(cx);
    }
}

/// The open search window and its view.
fn open_search_view(cx: &App) -> Option<(AnyWindowHandle, Entity<RemindersView>)> {
    let opened = cx.try_global::<RemindersWindow>()?.search.as_ref()?;
    Some((opened.handle, opened.view.upgrade()?))
}

/// Show the tasks matching `text` in every project in the search window, opening it if
/// needed.
///
/// `on_session_expired` runs if the server rejects the session for good.
pub fn open_search(
    text: &str,
    session: Arc<Session>,
    on_session_expired: impl Fn(&mut App) + 'static,
    cx: &mut App,
) {
    search_then(
        Some(text),
        session,
        Rc::new(on_session_expired),
        |_, _, _| {},
        cx,
    );
}

/// Bring the search window forward, searching for `text` if given, or open it doing so
/// (empty without `text`); then `then` it.
fn search_then(
    text: Option<&str>,
    session: Arc<Session>,
    on_session_expired: OnSessionExpired,
    then: impl FnOnce(AnyWindowHandle, &Entity<RemindersView>, &mut App) + 'static,
    cx: &mut App,
) {
    let open = cx
        .default_global::<RemindersWindow>()
        .search
        .as_ref()
        .filter(|opened| opened.view.upgrade().is_some())
        .map(|opened| (opened.handle, opened.view.clone(), Rc::clone(&opened.load)));
    if let Some((handle, view, load)) = open
        && let Some(view) = view.upgrade()
        && handle
            .update(cx, |_, window, cx| {
                if let Some(text) = text {
                    view.update(cx, |view, cx| view.set_server_search(text, window, cx));
                }
                window.activate_window();
            })
            .is_ok()
    {
        if let Some(text) = text {
            load.search(Source::Search(text.to_owned()), cx);
        }
        return then(handle, &view, cx);
    }

    let text = text.map(str::to_owned);
    let source = Source::Search(text.clone().unwrap_or_default());
    let options = crate::app_windows::options(
        crate::app_windows::WindowKind::Search,
        source.title(),
        1200.,
        560.,
        cx,
    );
    let opening_text = text.clone().unwrap_or_default();
    crate::app_windows::open_once(
        crate::app_windows::WindowKind::Search,
        (),
        cx,
        move |cx| reminders_ui::open_search(options, &opening_text, cx),
        move |handle, view, cx| {
            let opened = fill(handle, view, &source, session, on_session_expired, cx);
            let load = Rc::clone(&opened.load);
            cx.default_global::<RemindersWindow>().search = Some(opened);
            cx.subscribe(view, move |_, event, cx| {
                if let RemindersEvent::Search(text) = event {
                    load.search(Source::Search(text.to_string()), cx);
                }
            })
            .detach();
        },
        move |handle, view, cx| {
            // Asked for another search while the window opened: show the latest.
            if let Some(text) = text
                && let Some(load) = cx
                    .try_global::<RemindersWindow>()
                    .and_then(|open| open.search.as_ref())
                    .map(|opened| Rc::clone(&opened.load))
                && *load.source.borrow() != Source::Search(text.clone())
            {
                handle
                    .update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| view.set_server_search(&text, window, cx));
                    })
                    .ok();
                load.search(Source::Search(text), cx);
            }
            then(handle, view, cx);
        },
    );
}

/// Load `source` into a newly opened window, and wire up its details panel, refresh,
/// new reminder button and saved table layout.
fn fill(
    handle: AnyWindowHandle,
    view: &Entity<RemindersView>,
    source: &Source,
    session: Arc<Session>,
    on_session_expired: OnSessionExpired,
    cx: &mut App,
) -> Opened {
    let tasks: Tasks = Rc::default();
    attach_details_panel(
        handle,
        view,
        Rc::clone(&tasks),
        Arc::clone(&session),
        Rc::clone(&on_session_expired),
        cx,
    );

    let load = Rc::new(Loader {
        source: RefCell::new(source.clone()),
        handle,
        session,
        view: view.downgrade(),
        tasks,
        on_session_expired,
    });
    // Every reminders and search window shares the layout the user last left one in.
    let preferences = crate::app_preferences::get(cx);
    let double_click = double_click_action(preferences.reminder_double_click);
    view.update(cx, |view, cx| {
        view.set_table_layout(&preferences.tables.reminders, cx);
        view.set_double_click(double_click);
    });
    load.run(cx);
    cx.subscribe(view, {
        let load = Rc::clone(&load);
        move |_, event, cx| match event {
            RemindersEvent::Refresh => load.run(cx),
            RemindersEvent::NewReminder => crate::new_reminder_window::open(cx),
            RemindersEvent::TableLayoutChanged(layout) => {
                crate::app_preferences::update(cx, |preferences| {
                    preferences.tables.reminders = layout.clone();
                });
            }
            _ => {}
        }
    })
    .detach();
    Opened {
        handle,
        view: view.downgrade(),
        load,
    }
}

/// Make double-clicking a reminder in every open reminders and search window do `action`.
pub fn set_double_click(action: preferences::DoubleClickAction, cx: &mut App) {
    let action = double_click_action(action);
    let views: Vec<Entity<RemindersView>> = cx
        .try_global::<RemindersWindow>()
        .into_iter()
        .flat_map(|open| open.browse.iter().chain(&open.search))
        .filter_map(|opened| opened.view.upgrade())
        .collect();
    for view in views {
        view.update(cx, |view, _| view.set_double_click(action));
    }
}

/// The list's double-click action for the saved `action`.
fn double_click_action(action: preferences::DoubleClickAction) -> reminders_ui::DoubleClickAction {
    match action {
        preferences::DoubleClickAction::OpenDetails => reminders_ui::DoubleClickAction::OpenDetails,
        preferences::DoubleClickAction::Edit => reminders_ui::DoubleClickAction::Edit,
        preferences::DoubleClickAction::ToggleDone => reminders_ui::DoubleClickAction::ToggleDone,
        preferences::DoubleClickAction::OpenInBrowser => {
            reminders_ui::DoubleClickAction::OpenInBrowser
        }
    }
}

/// What the open reminders windows list, in the order they opened.
#[cfg(test)]
pub fn shown_sources(cx: &App) -> Vec<Source> {
    cx.try_global::<RemindersWindow>()
        .into_iter()
        .flat_map(|open| &open.browse)
        .filter(|opened| opened.view.upgrade().is_some())
        .map(Opened::source)
        .collect()
}

/// Reload the open reminders and search windows, and the tray's reminders, e.g. after
/// adding a reminder they may list.
pub fn reload(cx: &mut App) {
    crate::app_tray::reload(cx);
    let loads: Vec<Rc<Loader>> = cx
        .try_global::<RemindersWindow>()
        .into_iter()
        .flat_map(|open| open.browse.iter().chain(&open.search))
        .filter(|opened| opened.view.upgrade().is_some())
        .map(|opened| Rc::clone(&opened.load))
        .collect();
    for load in loads {
        load.run(cx);
    }
}

/// Show in every open reminders window whether `task_id` is being saved, with a spinner
/// on its rows.
pub fn set_task_pending(task_id: i64, pending: bool, cx: &mut App) {
    let views: Vec<_> = cx
        .try_global::<RemindersWindow>()
        .into_iter()
        .flat_map(|open| open.browse.iter().chain(&open.search))
        .filter_map(|opened| opened.view.upgrade())
        .collect();
    for view in views {
        view.update(cx, |view, cx| view.set_task_pending(task_id, pending, cx));
    }
}

/// One finished load: the list's reminders, their tasks and project titles by id.
struct Load {
    reminders: Vec<Reminder>,
    tasks: Vec<Task>,
    projects: HashMap<i64, String>,
}

/// Loads a window's tasks into its list, on open and on every refresh.
struct Loader {
    /// Changes when the search window searches again.
    source: RefCell<Source>,
    handle: AnyWindowHandle,
    session: Arc<Session>,
    view: WeakEntity<RemindersView>,
    tasks: Tasks,
    on_session_expired: OnSessionExpired,
}

impl Loader {
    /// Load `source` instead, titling the window after it.
    fn search(self: &Rc<Self>, source: Source, cx: &mut App) {
        let title = source.title();
        *self.source.borrow_mut() = source;
        self.handle
            .update(cx, |_, window, _| window.set_window_title(&title))
            .ok();
        self.run(cx);
    }

    fn run(self: &Rc<Self>, cx: &mut App) {
        let source = self.source.borrow().clone();
        let session = Arc::clone(&self.session);
        let load = cx.background_spawn(async move {
            let tasks = session.call(|client, token| source.tasks(client, token))?;
            // Only names projects in the details panel and colours tasks without a colour
            // of their own, so the list still shows without it.
            let projects = session
                .call(Client::projects)
                .inspect_err(|err| log::warn!("failed to load projects: {err:#}"))
                .unwrap_or_default();
            let mut reminders = reminders::from_tasks(&tasks);
            reminders::fill_project_colours(&mut reminders, &projects);
            let projects = projects
                .into_iter()
                .map(|project| (project.id, project.title))
                .collect();
            log::debug!(
                "{source:?}: {} tasks, {} reminders",
                tasks.len(),
                reminders.len()
            );
            Ok(Load {
                reminders,
                tasks,
                projects,
            })
        });
        let this = Rc::clone(self);
        cx.spawn(async move |cx| {
            let result = load.await;
            cx.update(|cx| this.finish(result, cx));
        })
        .detach();
    }

    fn finish(&self, result: Result<Load, vikunja::Error>, cx: &mut App) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        match result {
            Ok(Load {
                reminders,
                tasks,
                projects,
            }) => {
                let count = tasks.len();
                // Before `set_reminders`, which may ask for the open reminder's details.
                *self.tasks.borrow_mut() = Loaded {
                    tasks: tasks.into_iter().map(|task| (task.id, task)).collect(),
                    projects,
                };
                view.update(cx, |view, cx| {
                    view.set_reminders(&reminders, Some(count), cx);
                });
            }
            Err(vikunja::Error::Unauthorized) => (self.on_session_expired)(cx),
            Err(err) => {
                log::warn!("failed to load reminders: {err:#}");
                view.update(cx, |view, cx| view.set_error(err.to_string(), cx));
            }
        }
    }
}

/// Give the window a details panel: fill it when a reminder is opened, save the task when
/// it is marked done, close it on request, and open tasks in windows of their own.
fn attach_details_panel(
    handle: AnyWindowHandle,
    view: &Entity<RemindersView>,
    tasks: Tasks,
    session: Arc<Session>,
    on_session_expired: OnSessionExpired,
    cx: &mut App,
) {
    let details = cx.new(|_| ReminderDetailsView::new());
    view.update(cx, |view, cx| {
        view.set_details_panel(details.clone().into(), cx);
    });
    // The reminder the panel shows, to refresh it after a save.
    let shown: Rc<RefCell<Option<Reminder>>> = Rc::default();

    // Changes from the list, the panel or a task window all save the same way.
    let server = session.server();
    let save_task: SaveTask = {
        let targets = SaveTargets {
            view: view.downgrade(),
            details: details.downgrade(),
            tasks: Rc::clone(&tasks),
            shown: Rc::clone(&shown),
        };
        Rc::new(move |task_id, change, cx| {
            save_change(
                targets.clone(),
                Arc::clone(&session),
                Rc::clone(&on_session_expired),
                task_id,
                change,
                cx,
            );
        })
    };
    let open_task = {
        let tasks = Rc::clone(&tasks);
        let save_task = Rc::clone(&save_task);
        let server = server.clone();
        move |reminder: &Reminder, cx: &mut App| {
            let loaded = tasks.borrow();
            let Some(task) = loaded.tasks.get(&reminder.task_id) else {
                return log::warn!("no loaded task {} to open", reminder.task_id);
            };
            let info = loaded.details(reminder, task);
            drop(loaded);
            task_window::open(reminder, &info, server.clone(), Rc::clone(&save_task), cx);
        }
    };

    cx.subscribe(view, {
        let details = details.clone();
        let tasks = Rc::clone(&tasks);
        let shown = Rc::clone(&shown);
        let save_task = Rc::clone(&save_task);
        let open_task = open_task.clone();
        let server = server.clone();
        move |_, event, cx| match event {
            RemindersEvent::ShowDetails(reminder) => {
                let loaded = tasks.borrow();
                let Some(task) = loaded.tasks.get(&reminder.task_id) else {
                    log::warn!("no loaded task {} for reminder details", reminder.task_id);
                    return;
                };
                let info = loaded.details(reminder, task);
                drop(loaded);
                *shown.borrow_mut() = Some(reminder.clone());
                details.update(cx, |details, cx| details.set_details(&info, cx));
            }
            RemindersEvent::SetDone { task_id, done } => {
                save_task(*task_id, TaskChange::Done(*done), cx);
            }
            RemindersEvent::SetFavorite { task_id, favorite } => {
                save_task(*task_id, TaskChange::Favorite(*favorite), cx);
            }
            RemindersEvent::OpenTask(reminder) => open_task(reminder, cx),
            RemindersEvent::OpenInBrowser { task_id } => {
                task_window::open_in_browser(&server, *task_id, cx);
            }
            RemindersEvent::EditTask { task_id } => crate::edit_task_window::open(*task_id, cx),
            RemindersEvent::Refresh
            | RemindersEvent::NewReminder
            | RemindersEvent::Search(_)
            | RemindersEvent::TableLayoutChanged(_) => {}
        }
    })
    .detach();

    let view = view.downgrade();
    cx.subscribe(&details, move |_, event, cx| match *event {
        ReminderDetailsEvent::Close => {
            let Some(view) = view.upgrade() else {
                return;
            };
            handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| view.close_details(window, cx));
                })
                .ok();
        }
        ReminderDetailsEvent::SetDone { task_id, done } => {
            save_task(task_id, TaskChange::Done(done), cx);
        }
        ReminderDetailsEvent::SetFavorite { task_id, favorite } => {
            save_task(task_id, TaskChange::Favorite(favorite), cx);
        }
        ReminderDetailsEvent::Edit { task_id } => crate::edit_task_window::open(task_id, cx),
        ReminderDetailsEvent::OpenInBrowser { task_id } => {
            task_window::open_in_browser(&server, task_id, cx);
        }
        ReminderDetailsEvent::OpenInWindow { task_id } => {
            let reminder = shown
                .borrow()
                .clone()
                .filter(|reminder| reminder.task_id == task_id);
            if let Some(reminder) = reminder {
                open_task(&reminder, cx);
            }
        }
    })
    .detach();
}

/// What a save updates when it finishes.
#[derive(Clone)]
struct SaveTargets {
    view: WeakEntity<RemindersView>,
    details: WeakEntity<ReminderDetailsView>,
    tasks: Tasks,
    shown: Rc<RefCell<Option<Reminder>>>,
}

/// Save `change` to `task_id` on the server, then update the list and the panel.
fn save_change(
    targets: SaveTargets,
    session: Arc<Session>,
    on_session_expired: OnSessionExpired,
    task_id: i64,
    change: TaskChange,
    cx: &mut App,
) {
    // The list ignores a second toggle while this runs; the panel and task windows
    // could still ask, and one save at a time keeps the result predictable.
    if targets
        .view
        .upgrade()
        .is_some_and(|view| view.read(cx).is_task_pending(task_id))
    {
        return;
    }
    set_task_pending(task_id, true, cx);
    let save = cx.background_spawn(async move {
        session.call(|client, token| match change {
            TaskChange::Done(done) => client.set_task_done(token, task_id, done),
            TaskChange::Favorite(favorite) => client.set_task_favorite(token, task_id, favorite),
        })
    });
    cx.spawn(async move |cx| {
        let result = save.await;
        cx.update(|cx| {
            set_task_pending(task_id, false, cx);
            match result {
                Ok(task) => {
                    targets.saved(task, cx);
                    if matches!(change, TaskChange::Favorite(_)) {
                        reload_favorites(&targets.view, cx);
                    }
                }
                Err(vikunja::Error::Unauthorized) => on_session_expired(cx),
                Err(err) => {
                    log::warn!("failed to update task {task_id}: {err:#}");
                    task_window::failed(task_id, &err.to_string(), cx);
                    if let Some(details) = targets.details.upgrade() {
                        details.update(cx, |details, cx| {
                            if details.task_id() == Some(task_id) {
                                details.set_error(err.to_string(), cx);
                            }
                        });
                    }
                }
            }
        });
    })
    .detach();
}

impl SaveTargets {
    fn saved(&self, task: Task, cx: &mut App) {
        let (id, done, favorite) = (task.id, task.done, task.is_favorite);
        if let Some(view) = self.view.upgrade() {
            view.update(cx, |view, cx| {
                view.set_task_done(id, done, cx);
                view.set_task_favorite(id, favorite, cx);
            });
        }
        let mut shown = self.shown.borrow_mut();
        if let (Some(reminder), Some(details)) = (
            shown.as_mut().filter(|reminder| reminder.task_id == id),
            self.details.upgrade(),
        ) {
            reminder.task_done = done;
            reminder.task_favorite = favorite;
            let info = self.tasks.borrow().details(reminder, &task);
            details.update(cx, |details, cx| {
                if details.task_id() == Some(id) {
                    details.set_details(&info, cx);
                }
            });
        }
        drop(shown);
        task_window::saved(
            &task,
            |reminder, task| self.tasks.borrow().details(reminder, task),
            cx,
        );
        self.tasks.borrow_mut().tasks.insert(id, task);
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use login::Credentials;
    use vikunja::{ServerUrl, Token};

    use super::*;

    fn project(id: i64, title: &str) -> Source {
        Source::Project {
            id,
            title: title.into(),
            subproject_ids: Vec::new(),
        }
    }

    /// Nothing listens on the server's port, so any request fails at once.
    fn session() -> Arc<Session> {
        Arc::new(Session::new(Credentials {
            server: ServerUrl::parse("http://127.0.0.1:9").unwrap(),
            username: "test".into(),
            password: "test".into(),
            token: Token::new("test"),
            refresh_token: None,
        }))
    }

    /// The open windows, and the source the reminders window lists.
    /// The open windows, and the sources the reminders windows list.
    fn state(cx: &mut TestAppContext) -> (Vec<AnyWindowHandle>, Vec<Source>) {
        cx.update(|cx| (cx.windows(), shown_sources(cx)))
    }

    #[gpui_kit::test]
    fn opens_one_window_per_project(cx: &mut TestAppContext) {
        let session = session();
        let open_source = |source: Source, cx: &mut TestAppContext| {
            let session = Arc::clone(&session);
            cx.update(|cx| open(&source, session, |_| {}, cx));
            cx.run_until_parked();
        };
        cx.update(|cx| {
            gpui_kit::init(cx);
            reminders_ui::init(cx);
        });

        open_source(project(1, "Home"), cx);
        let (first, _) = state(cx);
        open_source(project(1, "Home"), cx);
        assert_eq!(
            state(cx),
            (first.clone(), vec![project(1, "Home")]),
            "reopening reuses it"
        );

        open_source(project(2, "Work"), cx);
        open_source(project(1, "Home"), cx);
        let (windows, sources) = state(cx);
        assert_eq!(windows.len(), 2, "another project gets its own window");
        assert_eq!(sources, [project(1, "Home"), project(2, "Work")]);

        // Once closed, a project opens in a new window again.
        cx.update(|cx| {
            first[0]
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        open_source(project(1, "Home"), cx);
        let (windows, sources) = state(cx);
        assert_eq!(windows.len(), 2);
        assert_eq!(sources, [project(2, "Work"), project(1, "Home")]);
    }

    #[gpui_kit::test]
    fn opens_one_favorites_window_beside_the_projects(cx: &mut TestAppContext) {
        let session = session();
        cx.update(|cx| {
            gpui_kit::init(cx);
            reminders_ui::init(cx);
            open(&project(1, "Home"), Arc::clone(&session), |_| {}, cx);
            open(&Source::Favorites, Arc::clone(&session), |_| {}, cx);
            open(&Source::Favorites, Arc::clone(&session), |_| {}, cx);
        });
        cx.run_until_parked();
        let (windows, sources) = state(cx);
        assert_eq!(
            windows.len(),
            2,
            "reopening the favorites reuses its window"
        );
        assert_eq!(sources, [project(1, "Home"), Source::Favorites]);
    }

    #[gpui_kit::test]
    fn keeps_one_search_window_beside_the_reminders_window(cx: &mut TestAppContext) {
        let session = session();
        cx.update(|cx| {
            gpui_kit::init(cx);
            reminders_ui::init(cx);
            open(&project(1, "Home"), Arc::clone(&session), |_| {}, cx);
            open_search("rent", Arc::clone(&session), |_| {}, cx);
        });
        cx.run_until_parked();
        let search_source = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                cx.try_global::<RemindersWindow>()
                    .and_then(|open| open.search.as_ref())
                    .map(Opened::source)
            })
        };
        let (windows, source) = state(cx);
        assert_eq!(windows.len(), 2, "a search doesn't replace the project");
        assert_eq!(source, [project(1, "Home")]);
        assert_eq!(search_source(cx), Some(Source::Search("rent".into())));

        cx.update(|cx| open_search("car", Arc::clone(&session), |_| {}, cx));
        cx.run_until_parked();
        let (again, _) = state(cx);
        assert_eq!(again, windows, "searching again reuses the search window");
        assert_eq!(search_source(cx), Some(Source::Search("car".into())));
    }
}
