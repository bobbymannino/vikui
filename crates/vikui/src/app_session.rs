//! The signed-in session, for app-wide actions that need the server (such as adding a
//! reminder from the menu bar). Unset while signed out.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{App, Global};
use login::Session;

/// Runs when the server rejects the session for good.
pub type OnSessionExpired = Rc<dyn Fn(&mut App)>;

#[derive(Clone)]
pub struct SignedIn {
    pub session: Arc<Session>,
    pub on_session_expired: OnSessionExpired,
}

#[derive(Default)]
struct Current(Option<SignedIn>);

impl Global for Current {}

pub fn set(session: Arc<Session>, on_session_expired: OnSessionExpired, cx: &mut App) {
    cx.set_global(Current(Some(SignedIn {
        session,
        on_session_expired,
    })));
}

pub fn clear(cx: &mut App) {
    cx.set_global(Current(None));
}

pub fn get(cx: &App) -> Option<SignedIn> {
    cx.try_global::<Current>()
        .and_then(|current| current.0.clone())
}

#[cfg(test)]
pub mod testing {
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui_kit::{AnyWindowHandle, App, TestAppContext};
    use login::{Credentials, Session};
    use vikunja::{ServerUrl, Token};

    /// A session whose server nothing listens on, so any request fails at once.
    pub fn session() -> Arc<Session> {
        Arc::new(Session::new(Credentials {
            server: ServerUrl::parse("http://127.0.0.1:9").unwrap(),
            username: "test".into(),
            password: "test".into(),
            token: Token::new("test"),
            refresh_token: None,
        }))
    }

    /// Sign in to [`session`].
    pub fn sign_in(cx: &mut App) {
        super::set(session(), Rc::new(|_| {}), cx);
    }

    /// Check that `open` opens nothing while signed out and, signed in, one window
    /// however often it is called, while that window opens or once it has. Call it
    /// before any other window opens; it gives back the window.
    pub fn assert_opens_once_signed_in(
        cx: &mut TestAppContext,
        open: impl Fn(&mut App),
    ) -> AnyWindowHandle {
        cx.update(&open);
        cx.run_until_parked();
        assert!(
            cx.update(|cx| cx.windows().is_empty()),
            "signed out: no window"
        );

        cx.update(|cx| {
            sign_in(cx);
            open(cx);
            open(cx);
        });
        cx.run_until_parked();
        let windows = cx.update(|cx| cx.windows());
        assert_eq!(windows.len(), 1, "asked again while it opens: one window");
        cx.update(&open);
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| cx.windows()),
            windows,
            "asked again: the same window"
        );
        windows[0]
    }
}
