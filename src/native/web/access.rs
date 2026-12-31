//! HTTP authentication is independent of Matter credentials. A browser and
//! an agent each have one way in. Neither can use the other's credential.
use super::*;
use crate::native::auth::{self, Digest, Store};

const UNAVAILABLE: &str = "503 Service Unavailable";
const SIGN_IN: &str = "401 Unauthorized";
const COOKIE: &str = "gw_browser";

pub(super) struct Gate {
    pub store: Store,
    pub(super) saved: Cell<Option<(Digest, Instant, crate::native::transfer::Receipt)>>,
    pub(super) backup_guard: RefCell<Option<(Instant, std::fs::File)>>,
    pub(super) moving: Cell<Option<Instant>>,
    login_csrf: String,
    #[cfg(test)]
    signed_in_fixture: bool,
}

pub(super) struct Browser {
    pub(super) session: Digest,
    pub view: auth::View,
}

pub(super) enum Change {
    Login {
        code: Zeroizing<String>,
        next: String,
    },
    Logout(Digest),
    LogoutAll(Digest),
    BrowserCode(Digest),
    ExistingKey {
        session: Digest,
        revision: u64,
        name: String,
        key: Zeroizing<String>,
    },
    Create {
        invite: bool,
        session: Digest,
        revision: u64,
        name: String,
    },
    Revoke {
        session: Digest,
        id: String,
    },
}

pub(super) fn bearer(value: &str) -> Option<&str> {
    let (scheme, key) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("Bearer")
        .then(|| key.trim_start_matches(' '))
}

impl Gate {
    pub fn new(dir: impl AsRef<std::path::Path>) -> Self {
        Self {
            store: Store::new(dir),
            saved: Cell::default(),
            backup_guard: RefCell::default(),
            moving: Cell::default(),
            login_csrf: random_hex(),
            #[cfg(test)]
            signed_in_fixture: false,
        }
    }

    // A second export attempt revokes permission to stop. It cannot
    // shorten the restart pause earned by an earlier completed download.
    pub(super) fn recent_backup(&self) -> bool {
        let mut guard = self.backup_guard.borrow_mut();
        if guard
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() >= Duration::from_secs(900))
        {
            guard.take();
        }
        guard.is_some()
    }

    // Older form and routing tests simulate a browser which is already signed in.
    #[cfg(test)]
    pub fn fixture() -> Self {
        Self {
            signed_in_fixture: true,
            ..Self::new("")
        }
    }

    pub async fn browser(&self, cookies: Option<&str>) -> Parsed<Option<Browser>> {
        #[cfg(test)]
        if self.signed_in_fixture {
            return Ok(Some(Browser {
                session: [0; 32],
                view: Default::default(),
            }));
        }
        let mut candidates = cookies.unwrap_or_default().split(';').filter_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == COOKIE).then_some(value)
        });
        let Some(value) = candidates.next() else {
            return Ok(None);
        };
        if candidates.next().is_some()
            || value.len() != 64
            || !value.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Ok(None);
        }
        let session = auth::cookie_hash(value);
        let store = self.store.clone();
        let view = blocking::unblock(move || store.session(&session))
            .await
            .map_err(|_| UNAVAILABLE)?;
        Ok(view.map(|view| Browser { session, view }))
    }

    pub async fn agent(&self, header: Option<&str>) -> Parsed<bool> {
        let Some(digest) = header.and_then(bearer).and_then(auth::bearer_hash) else {
            return Ok(false);
        };
        let store = self.store.clone();
        blocking::unblock(move || store.authorized(&digest))
            .await
            .map_err(|_| UNAVAILABLE)
    }

    pub fn sign_in(&self, theme: Theme, next: &str, error: Option<&str>) -> String {
        let status = if error.is_some() { SIGN_IN } else { "200 OK" };
        themed_response(
            status,
            "",
            &dashboard::login(theme, &self.login_csrf, next, error),
            theme,
        )
    }

    pub fn login_form(&self, body: &str) -> Parsed<Change> {
        let mut fields = forms::fields(body, &self.login_csrf)?;
        let code = fields.remove("code").ok_or(BAD)?;
        let next = fields.remove("next").ok_or(BAD)?;
        // Only an existing local GET route may become a Location header.
        if !fields.is_empty() || next.chars().any(char::is_control) || page(&next).is_err() {
            return Err(BAD);
        }
        Ok(Change::Login {
            code,
            next: next.to_string(),
        })
    }

    // Mutations run outside the socket-read deadline. The store checks the
    // grant and revision again under its lock before writing a new key.
    pub async fn apply(&self, change: Change, theme: Theme) -> String {
        let store = self.store.clone();
        let unavailable = || {
            themed_response(
                UNAVAILABLE,
                "",
                &dashboard::login(
                    theme,
                    &self.login_csrf,
                    "/",
                    Some(&format!(
                        "Access settings are unavailable. Run {} status on the gateway.",
                        auth::Command::prefix()
                    )),
                ),
                theme,
            )
        };
        match change {
            Change::Login { code, next } => {
                match blocking::unblock(move || store.login(&code)).await {
                    Ok(Some(value)) => session_redirect(&next, &value, auth::SESSION_SECONDS),
                    Ok(None) => self.sign_in(theme, &next, Some("That code is invalid or expired. Run the command above for a new code.")),
                    Err(_) => unavailable(),
                }
            }
            Change::Logout(session) => {
                match blocking::unblock(move || store.logout(&session)).await {
                    Ok(()) => session_redirect("/", "", 0),
                    Err(_) => unavailable(),
                }
            }
            Change::LogoutAll(session) => {
                match blocking::unblock(move || store.logout_all(&session)).await {
                    Ok(()) => session_redirect("/", "", 0),
                    Err(_) => unavailable(),
                }
            }
            Change::BrowserCode(session) => {
                match blocking::unblock(move || store.issue_code(Some(&session))).await {
                    Ok(code) => {
                        let html = Zeroizing::new(dashboard::browser_code(theme, &code));
                        themed_response("200 OK", "", &html, theme)
                    }
                    Err(_) => unavailable(),
                }
            }
            Change::ExistingKey {
                session,
                revision,
                name,
                key,
            } => match blocking::unblock(move || store.add_key(&session, revision, &name, &key))
                .await
            {
                Ok(()) => redirect("/settings#agents"),
                Err(_) => redirect("/settings?result=access#agents"),
            },
            Change::Create {
                session,
                revision,
                name,
                invite,
            } => match blocking::unblock(move || {
                if invite {
                    store.invite(&session, revision, &name)
                } else {
                    store.create(&session, revision, &name)
                }
            })
            .await
            {
                Ok(value) => {
                    let render = if invite {
                        dashboard::invite_page
                    } else {
                        dashboard::key_page
                    };
                    let html = Zeroizing::new(render(theme, &value));
                    themed_response("200 OK", "", &html, theme)
                }
                Err(_) => redirect("/settings?result=access#agents"),
            },
            Change::Revoke { session, id } => {
                match blocking::unblock(move || store.revoke(&session, &id)).await {
                    Ok(()) => redirect("/settings#agents"),
                    Err(_) => redirect("/settings?result=access#agents"),
                }
            }
        }
    }
}

impl Browser {
    pub fn change(&self, path: &str, body: &str, token: &str) -> Parsed<Change> {
        let mut fields = forms::fields(body, token)?;
        let session = self.session;
        let change = match path {
            "/auth/logout" => Change::Logout(session),
            "/auth/browser" => Change::BrowserCode(session),
            "/auth/logout-all"
                if fields
                    .remove("confirm")
                    .as_deref()
                    .is_some_and(|v| v == "all") =>
            {
                Change::LogoutAll(session)
            }
            "/auth/add-key" => Change::ExistingKey {
                session,
                revision: decimal(&fields.remove("revision").ok_or(BAD)?)?,
                name: fields
                    .remove("name")
                    .map_or_else(String::new, |v| v.to_string()),
                key: fields.remove("key").ok_or(BAD)?,
            },
            "/auth/create" | "/auth/invite" => Change::Create {
                invite: path == "/auth/invite",
                session,
                revision: decimal(&fields.remove("revision").ok_or(BAD)?)?,
                name: fields
                    .remove("name")
                    .map_or_else(String::new, |v| v.to_string()),
            },
            "/auth/revoke" => {
                let id = fields.remove("id").ok_or(BAD)?;
                if id.len() != 8 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(BAD);
                }
                Change::Revoke {
                    session,
                    id: id.to_string(),
                }
            }
            _ => return Err(BAD),
        };
        if !fields.is_empty() {
            return Err(BAD);
        }
        Ok(change)
    }
}

fn session_redirect(path: &str, value: &str, age: u64) -> String {
    response(
        "303 See Other",
        &format!(
            "Location: {path}\r\nSet-Cookie: {COOKIE}={value}; Max-Age={age}; Path=/; HttpOnly; SameSite=Strict\r\n"
        ),
        "",
    )
}
