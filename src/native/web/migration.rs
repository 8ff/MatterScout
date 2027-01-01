//! Only an authenticated live owner can export. Imports use a separate,
//! temporary installer on an empty box with its own sign-in and no radio.
use super::*;
use crate::native::{
    auth,
    dashboard::migration::{Step, render},
    transfer,
};
use anyhow::{bail, ensure};
use futures_lite::{future::block_on, stream};
use multer::{Constraints, Multipart, SizeLimit, bytes::Bytes};
use std::{
    fs::{self, File, Permissions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const COOKIE: &str = "ms_install";
const SESSION: Duration = Duration::from_secs(30 * 60);
const MAX_BODY: usize = transfer::MAX_UPLOAD + MAX_HEAD;

/// Keep proof of this snapshot local to its HTTP request until the entire
/// response is written. The owner must still confirm the file was saved.
pub(super) struct Delivery {
    owner: auth::Digest,
    receipt: transfer::Receipt,
    activity: Option<File>,
}

impl Delivery {
    pub async fn send(
        self,
        stream: &mut (impl AsyncWrite + Unpin),
        reply: String,
        gate: &access::Gate,
    ) {
        // Leave time to transfer larger archives on a slow SSH connection.
        if write_reply(stream, reply, Duration::from_secs(300)).await {
            let at = Instant::now();
            gate.backup_guard
                .replace(self.activity.map(|lock| (at, lock)));
            gate.saved.set(Some((self.owner, at, self.receipt)));
        }
    }
}

pub(super) struct Export {
    owner: auth::Digest,
    password: Zeroizing<String>,
    repeat: Zeroizing<String>,
}
pub(super) fn export_error(theme: Theme, message: &str) -> String {
    themed_response(
        "422 Unprocessable Content",
        "",
        &render(theme, "", Step::ExportError, Some(message)),
        theme,
    )
}
impl Export {
    pub fn parse(body: &str, csrf: &str, owner: auth::Digest) -> Parsed<Self> {
        let mut fields = forms::fields(body, csrf)?;
        let password = fields.remove("password").ok_or(BAD)?;
        let repeat = fields.remove("repeat").ok_or(BAD)?;
        if !fields.is_empty() {
            return Err(BAD);
        }
        Ok(Self {
            owner,
            password,
            repeat,
        })
    }

    pub async fn download(
        self,
        gate: &access::Gate,
        theme: Theme,
        pending: &mut Option<Delivery>,
    ) -> String {
        let store = gate.store.clone();
        if self.password != self.repeat {
            return export_error(
                theme,
                "The passphrases didn’t match. Please enter them again.",
            );
        }
        let Ok(password) = transfer::password(self.password) else {
            return export_error(
                theme,
                "Use a unique passphrase with at least 12 characters and at most 256 bytes.",
            );
        };
        let result = blocking::unblock(move || -> Result<_> {
            ensure!(store.session(&self.owner)?.is_some(), "Sign in again");
            let activity = gateway::managed()
                .then(|| crate::native::updates::activity(store.root()))
                .transpose()?;
            let (archive, _, receipt) = transfer::export(store.root(), password, true)?;
            ensure!(store.session(&self.owner)?.is_some(), "Sign in again");
            Ok((archive, receipt, activity))
        })
        .await;
        let Ok((archive, Some(receipt), activity)) = result else {
            return export_error(
                theme,
                "Couldn’t verify the whole backup. Finish pairing or editing, then try again. Check the storage and file permissions if this continues.",
            );
        };
        *pending = Some(Delivery {
            owner: self.owner,
            receipt,
            activity,
        });
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"matterscout-backup.tar.age\"\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n{archive}",
            archive.len()
        )
    }
}

struct Setup {
    base: PathBuf,
    auth: auth::Store,
    csrf: String,
    first_start: bool,
    staged: Option<(String, transfer::Staged)>,
    done: bool,
}

impl Setup {
    fn signed_in(&self, cookies: Option<&str>) -> bool {
        let mut values = cookies.unwrap_or_default().split(';').filter_map(|kv| {
            let (key, value) = kv.trim().split_once('=')?;
            (key == COOKIE).then_some(value)
        });
        values.next().is_some_and(|token| {
            values.next().is_none()
                && self
                    .auth
                    .session(&auth::cookie_hash(token))
                    .is_ok_and(|view| view.is_some())
        })
    }

    fn show(&self, theme: Theme, signed_in: bool, error: Option<&str>) -> String {
        let step = if !signed_in {
            Step::SignIn
        } else if let Some((revision, pending)) = &self.staged {
            Step::Review {
                report: &pending.report,
                revision,
            }
        } else {
            Step::Choose {
                new: self.first_start,
            }
        };
        themed_response("200 OK", "", &render(theme, &self.csrf, step, error), theme)
    }

    fn finish(&mut self, theme: Theme, restored: bool) -> String {
        self.done = true;
        themed_response(
            "200 OK",
            "Set-Cookie: ms_install=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict\r\n",
            &render(
                theme,
                "",
                Step::Finished {
                    restored,
                    managed: crate::container::enabled(),
                },
                None,
            ),
            theme,
        )
    }

    async fn request(&mut self, reader: &mut (impl AsyncRead + Unpin)) -> Parsed<String> {
        let mut buf = request_buffer();
        let mut theme = Theme::default();
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let Head {
            req, len, initial, ..
        } = deadline(
            IO_LIMIT,
            read_head(reader, &mut buf, &mut headers, &mut theme, Scope::Local),
        )
        .await
        .ok_or("408 Request Timeout")??;
        let authorized = self.signed_in(unique(req.headers, "Cookie")?);
        if req.method == Some("GET") && req.path == Some("/") && len == 0 && initial.is_empty() {
            return Ok(self.show(theme, authorized, None));
        }
        if req.method != Some("POST") || len == 0 || initial.len() > len {
            return Err(BAD);
        }
        browser_post(req.headers)?;
        let path = req.path.ok_or(BAD)?;
        if !authorized && path != "/setup/login" {
            return Err(FORBIDDEN);
        }
        let content_type = unique(req.headers, "Content-Type")?.ok_or(BAD)?;
        let uploading = path == "/setup/review";
        let limit = if uploading { MAX_BODY } else { MAX_FORM };
        if len > limit {
            return Err("413 Content Too Large");
        }
        if !uploading && content_type != "application/x-www-form-urlencoded" {
            return Err(BAD);
        }
        let mut body = Zeroizing::new(vec![0; len]);
        body[..initial.len()].copy_from_slice(initial);
        reader
            .read_exact(&mut body[initial.len()..])
            .await
            .map_err(|_| BAD)?;
        if uploading {
            if self.staged.is_some() {
                return Err(BAD);
            }
            let (passphrase, bytes) = parts(content_type, body, &self.csrf).await?;
            let Ok(password) = transfer::password(passphrase) else {
                return Ok(self.show(
                    theme,
                    true,
                    Some("Check the backup passphrase and try again."),
                ));
            };
            // This one-owner process has no active gateway tasks. Run verification
            // here so cancellation cannot leave a detached import in progress.
            let Ok(staged) = transfer::inspect(&self.base, &bytes, password) else {
                let message = "Couldn’t verify this backup. Check the file and passphrase. No gateway data was installed.";
                return Ok(self.show(theme, true, Some(message)));
            };
            self.staged = Some((random_hex(), staged));
            return Ok(redirect("/"));
        }
        let mut fields = forms::fields(std::str::from_utf8(&body).map_err(|_| BAD)?, &self.csrf)?;
        let field = |name: &str| fields.get(name).map(|s| s.as_str());
        match path {
            "/setup/login" if !authorized && fields.len() == 1 => {
                match self
                    .auth
                    .login(field("code").ok_or(BAD)?)
                    .map_err(|_| FORBIDDEN)?
                {
                    Some(token) => {
                        self.csrf = random_hex();
                        Ok(response(
                            "303 See Other",
                            &format!(
                                "Location: /\r\nSet-Cookie: {COOKIE}={}; Path=/; Max-Age=1800; HttpOnly; SameSite=Strict\r\n",
                                token.as_str()
                            ),
                            "",
                        ))
                    }
                    None => Ok(self.show(
                        theme,
                        false,
                        Some("Check your setup code or restart setup to get a new one."),
                    )),
                }
            }
            "/setup/cancel" if fields.is_empty() => {
                self.staged = None;
                Ok(redirect("/"))
            }
            "/setup/new"
                if self.first_start
                    && self.staged.is_none()
                    && fields.len() == 1
                    && field("confirm") == Some("new") =>
            {
                File::create_new(self.base.join(".create-new")).map_err(|_| BAD)?;
                Ok(self.finish(theme, false))
            }
            "/setup/restore" if fields.len() == 2 && field("confirm") == Some("restore") => {
                let revision = fields.remove("revision").ok_or(BAD)?;
                if self
                    .staged
                    .as_ref()
                    .is_none_or(|(seen, _)| *seen != *revision)
                {
                    return Err(FORBIDDEN);
                }
                let (_, staged) = self.staged.take().ok_or(BAD)?;
                if staged.publish().is_err() {
                    let message = "Couldn’t finish the import. Check storage and existing state before continuing.";
                    return Ok(self.show(theme, true, Some(message)));
                }
                Ok(self.finish(theme, true))
            }
            _ => Err(FORBIDDEN),
        }
    }

    async fn serve(&mut self, listener: &Async<TcpListener>) -> Result<()> {
        while !self.done {
            let (mut stream, _) = listener.accept().await?;
            let output = match deadline(Duration::from_secs(300), self.request(&mut stream)).await {
                Some(Ok(reply)) => reply,
                Some(Err(status)) => response(status, "", ""),
                None => response("408 Request Timeout", "", ""),
            };
            write_reply(&mut stream, output, IO_LIMIT).await;
            finish_connection(&mut stream).await;
        }
        Ok(())
    }
}

async fn parts(
    content_type: &str,
    body: Zeroizing<Vec<u8>>,
    token: &str,
) -> Parsed<(Zeroizing<String>, Bytes)> {
    let boundary = multer::parse_boundary(content_type).map_err(|_| BAD)?;
    if !(1..=70).contains(&boundary.len()) {
        return Err(BAD);
    }
    let limits = SizeLimit::new()
        .whole_stream(MAX_BODY as u64)
        .per_field(256)
        .for_field("csrf", 32)
        .for_field("backup", transfer::MAX_UPLOAD as u64);
    let constraints = Constraints::new()
        .allowed_fields(vec!["csrf", "backup", "password"])
        .size_limit(limits);
    let stream = stream::once(Ok::<_, std::io::Error>(Bytes::from_owner(body)));
    let mut form = Multipart::with_constraints(stream, boundary, constraints);
    let csrf = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if csrf.name() != Some("csrf")
        || csrf.file_name().is_some()
        || token.is_empty()
        || csrf.bytes().await.map_err(|_| BAD)?.as_ref() != token.as_bytes()
    {
        return Err(FORBIDDEN);
    }
    let upload = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if upload.name() != Some("backup") {
        return Err(BAD);
    }
    let ciphertext = upload.bytes().await.map_err(|_| BAD)?;
    let pass = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if pass.name() != Some("password") || pass.file_name().is_some() {
        return Err(BAD);
    }
    let pass = Zeroizing::new(pass.bytes().await.map_err(|_| BAD)?.to_vec());
    if ciphertext.is_empty() || form.next_field().await.map_err(|_| BAD)?.is_some() {
        return Err(BAD);
    }
    Ok((
        Zeroizing::new(std::str::from_utf8(&pass).map_err(|_| BAD)?.to_owned()),
        ciphertext,
    ))
}

pub(crate) fn wizard(first_start: bool) -> Result<()> {
    let base = Path::new(".").canonicalize()?;
    let login = tempfile::Builder::new()
        .prefix(".matterscout-setup-")
        .tempdir_in(&base)?;
    fs::set_permissions(login.path(), Permissions::from_mode(0o700))?;
    let mut setup = Setup {
        base,
        auth: auth::Store::new(login.path()),
        csrf: random_hex(),
        first_start,
        staged: None,
        done: false,
    };
    let listener = demo::listener(false)?;
    let code = setup.auth.challenge()?;
    eprintln!(
        "Open http://127.0.0.1:5580/ to set up this gateway.\nOne-time setup code: {}\nThis code expires in 10 minutes. Keep this terminal open.",
        code.as_str()
    );
    drop(code);
    block_on(or(
        async {
            match deadline(SESSION, setup.serve(&listener)).await {
                Some(result) => result,
                None => bail!("Setup expired. Start setup again."),
            }
        },
        async {
            demo::shutdown().await?;
            bail!("Setup cancelled.")
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::io::Cursor;

    #[test]
    fn only_a_complete_response_qualifies_for_stop() {
        let gate = access::Gate::fixture();
        let delivery = || Delivery {
            owner: [1; 32],
            receipt: transfer::Receipt::fixture(),
            activity: Some(tempfile::tempfile().unwrap()),
        };
        block_on(async {
            let mut short = [0u8; 4];
            let mut writer = Cursor::new(short.as_mut_slice());
            delivery().send(&mut writer, "partial".into(), &gate).await;
            assert!(gate.saved.get().is_none());
            assert!(!gate.recent_backup());
            let mut writer = Cursor::new(Vec::new());
            delivery().send(&mut writer, "complete".into(), &gate).await;
            assert_eq!(writer.into_inner(), b"complete");
            assert!(
                gate.saved
                    .get()
                    .is_some_and(|(owner, _, _)| owner == [1; 32])
            );
            assert!(gate.recent_backup());
            gate.saved.set(None);
            let mut writer = Cursor::new(short.as_mut_slice());
            delivery().send(&mut writer, "partial".into(), &gate).await;
            assert!(gate.saved.get().is_none() && gate.recent_backup());
            gate.backup_guard.borrow_mut().as_mut().unwrap().0 -= Duration::from_secs(901);
            assert!(!gate.recent_backup());
        });
    }

    #[test]
    fn export_requires_exact_fields_and_owner_csrf() {
        let parse = |body: &str| Export::parse(body, "token", [2; 32]);
        let good = "csrf=token&password=sample&repeat=sample";
        assert!(parse(good).is_ok());
        assert!(parse("csrf=wrong&password=sample&repeat=sample").is_err());
        assert!(parse("csrf=token&password=sample").is_err());
        assert!(parse(&format!("{good}&repeat=other")).is_err());
        assert!(parse(&format!("{good}&path=other")).is_err());
    }
}
