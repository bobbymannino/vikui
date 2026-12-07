//! Opens the window to create and edit saved filters (one at a time; opening it again
//! brings it to the front), loads the filters into it, and creates or saves what it
//! reports.
//!
//! Vikunja lists saved filters among the projects; each one's query comes from its own
//! request. After a save the main window's projects (and so the Projects menu) and the
//! open reminders windows reload, so they show the new name and the query's tasks.

use filter_editor_ui::{FilterEditorEvent, FilterEditorView};
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, WeakEntity};
use vikunja::{Client, FilterDraft, ProjectKind, SavedFilter, Token};

use crate::app_session::SignedIn;

/// Open the window, or bring it to the front. Does nothing while signed out.
pub fn open(cx: &mut App) {
    open_then(cx, |_, _, _| {});
}

/// Open the window, or bring it to the front, then `then` it. Does nothing while signed
/// out.
fn open_then(
    cx: &mut App,
    then: impl FnOnce(AnyWindowHandle, &Entity<FilterEditorView>, &mut App) + 'static,
) {
    crate::app_windows::show_signed_in(
        crate::app_windows::WindowKind::FilterEditor,
        (),
        "Edit Saved Filters",
        cx,
        filter_editor_ui::open,
        setup,
        then,
    );
}

/// Load the saved filters into a newly opened window and save what it reports.
fn setup(
    handle: AnyWindowHandle,
    view: &Entity<FilterEditorView>,
    signed_in: SignedIn,
    cx: &mut App,
) {
    load(handle, view.downgrade(), signed_in.clone(), cx);
    cx.subscribe(view, move |view, event, cx| {
        let (filter_id, draft) = match event {
            FilterEditorEvent::Create(draft) => (None, draft.clone()),
            FilterEditorEvent::Update { filter_id, draft } => (Some(*filter_id), draft.clone()),
        };
        save(
            handle,
            view.downgrade(),
            filter_id,
            draft,
            signed_in.clone(),
            cx,
        );
    })
    .detach();
}

/// Open the window on `filter_id`'s saved filter, or bring it to the front showing it. Does
/// nothing while signed out.
pub fn edit(filter_id: i64, cx: &mut App) {
    open_then(cx, move |handle, view, cx| {
        handle
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| view.show_filter(filter_id, window, cx));
            })
            .ok();
    });
}

fn load(
    handle: AnyWindowHandle,
    view: WeakEntity<FilterEditorView>,
    signed_in: SignedIn,
    cx: &mut App,
) {
    let session = signed_in.session;
    let load = cx.background_spawn(async move { session.call(load_filters) });
    cx.spawn(async move |cx| {
        let result = load.await;
        cx.update(|cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            match result {
                Ok(filters) => {
                    handle
                        .update(cx, |_, window, cx| {
                            view.update(cx, |view, cx| view.set_filters(filters, window, cx));
                        })
                        .ok();
                }
                Err(vikunja::Error::Unauthorized) => (signed_in.on_session_expired)(cx),
                Err(err) => {
                    log::warn!("failed to load saved filters to edit: {err:#}");
                    view.update(cx, |view, cx| {
                        view.set_load_error(format!("Couldn't load the saved filters: {err}"), cx);
                    });
                }
            }
        });
    })
    .detach();
}

/// Every saved filter with its query: Vikunja lists them among the projects, without
/// their queries.
fn load_filters(client: &Client, token: &Token) -> Result<Vec<SavedFilter>, vikunja::Error> {
    client
        .projects(token)?
        .iter()
        .filter_map(|project| match project.kind() {
            ProjectKind::SavedFilter { filter_id } => Some(filter_id),
            ProjectKind::Project | ProjectKind::Favorites => None,
        })
        .map(|filter_id| client.saved_filter(token, filter_id))
        .collect()
}

/// Create a saved filter (`filter_id` is `None`) or save over one.
fn save(
    handle: AnyWindowHandle,
    view: WeakEntity<FilterEditorView>,
    filter_id: Option<i64>,
    draft: FilterDraft,
    signed_in: SignedIn,
    cx: &mut App,
) {
    let session = signed_in.session;
    let save = cx.background_spawn(async move {
        session.call(|client, token| match filter_id {
            None => client.create_saved_filter(token, &draft),
            Some(filter_id) => client.update_saved_filter(token, filter_id, &draft),
        })
    });
    cx.spawn(async move |cx| {
        let result = save.await;
        cx.update(|cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            match result {
                Ok(filter) => {
                    handle
                        .update(cx, |_, window, cx| {
                            view.update(cx, |view, cx| view.saved(filter, window, cx));
                        })
                        .ok();
                    crate::reload_projects(cx);
                    crate::reminders_window::reload(cx);
                }
                Err(vikunja::Error::Unauthorized) => (signed_in.on_session_expired)(cx),
                Err(err) => {
                    log::warn!("failed to save saved filter {filter_id:?}: {err:#}");
                    view.update(cx, |view, cx| {
                        view.set_error(format!("Couldn't save the filter: {err}"), cx);
                    });
                }
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {

    use gpui_kit::TestAppContext;

    use super::*;
    use crate::app_session::testing;

    #[gpui_kit::test]
    fn opens_one_window_and_only_when_signed_in(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            filter_editor_ui::init(cx);
        });
        testing::assert_opens_once_signed_in(cx, open);
    }
}
