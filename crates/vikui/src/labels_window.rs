//! Opens the labels window (one at a time; opening it again brings it to the front),
//! loads every label into it, and creates or saves the labels it reports.
//!
//! After a save, open reminders windows reload so they show the new name and colour.

use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, WeakEntity};
use labels_ui::{LabelsEvent, LabelsView};
use vikunja::LabelDraft;

use crate::app_session::SignedIn;

/// Open the labels window, or bring it to the front. Does nothing while signed out.
pub fn open(cx: &mut App) {
    crate::app_windows::show_signed_in(
        crate::app_windows::WindowKind::Labels,
        (),
        "Labels",
        cx,
        labels_ui::open,
        setup,
        |_, _, _| {},
    );
}

/// Load the labels into a newly opened window and save what it reports.
fn setup(handle: AnyWindowHandle, view: &Entity<LabelsView>, signed_in: SignedIn, cx: &mut App) {
    load(handle, view.downgrade(), signed_in.clone(), cx);
    cx.subscribe(view, move |view, event, cx| {
        let (label_id, draft) = match event {
            LabelsEvent::Create(draft) => (None, draft.clone()),
            LabelsEvent::Update { label_id, draft } => (Some(*label_id), draft.clone()),
        };
        save(
            handle,
            view.downgrade(),
            label_id,
            draft,
            signed_in.clone(),
            cx,
        );
    })
    .detach();
}

fn load(handle: AnyWindowHandle, view: WeakEntity<LabelsView>, signed_in: SignedIn, cx: &mut App) {
    let session = signed_in.session;
    let load = cx.background_spawn(async move { session.call(vikunja::Client::labels) });
    cx.spawn(async move |cx| {
        let result = load.await;
        cx.update(|cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            match result {
                Ok(labels) => {
                    handle
                        .update(cx, |_, window, cx| {
                            view.update(cx, |view, cx| view.set_labels(labels, window, cx));
                        })
                        .ok();
                }
                Err(vikunja::Error::Unauthorized) => (signed_in.on_session_expired)(cx),
                Err(err) => {
                    log::warn!("failed to load labels: {err:#}");
                    view.update(cx, |view, cx| {
                        view.set_load_error(format!("Couldn't load the labels: {err}"), cx);
                    });
                }
            }
        });
    })
    .detach();
}

/// Create a label (`label_id` is `None`) or save over one.
fn save(
    handle: AnyWindowHandle,
    view: WeakEntity<LabelsView>,
    label_id: Option<i64>,
    draft: LabelDraft,
    signed_in: SignedIn,
    cx: &mut App,
) {
    let session = signed_in.session;
    let save = cx.background_spawn(async move {
        session.call(|client, token| match label_id {
            None => client.create_label(token, &draft),
            Some(label_id) => client.update_label(token, label_id, &draft),
        })
    });
    cx.spawn(async move |cx| {
        let result = save.await;
        cx.update(|cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            match result {
                Ok(label) => {
                    handle
                        .update(cx, |_, window, cx| {
                            view.update(cx, |view, cx| view.saved(label, window, cx));
                        })
                        .ok();
                    crate::reminders_window::reload(cx);
                }
                Err(vikunja::Error::Unauthorized) => (signed_in.on_session_expired)(cx),
                Err(err) => {
                    log::warn!("failed to save label {label_id:?}: {err:#}");
                    view.update(cx, |view, cx| {
                        view.set_error(format!("Couldn't save the label: {err}"), cx);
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
            labels_ui::init(cx);
        });
        testing::assert_opens_once_signed_in(cx, open);
    }
}
