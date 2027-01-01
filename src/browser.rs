//! Host URL dispatch, with separate policies for mail links and authorization.

use std::sync::Arc;

type OpenUrl = dyn Fn(&str) -> Result<(), String> + Send + Sync;

/// The URL service carried by [`crate::PlatformContext`].
///
/// The default uses the system browser, preferring Linux's desktop portal for
/// authorization. Hosts without desktop launchers supply a callback with
/// [`Self::new`], and hosts with a dedicated sign-in session add it with
/// [`Self::with_authorization`]. Clones share the callbacks' state.
#[derive(Clone, Default)]
pub struct ExternalUrlOpener {
    handler: Option<Arc<OpenUrl>>,
    authorization: Option<Arc<OpenUrl>>,
}

impl ExternalUrlOpener {
    /// Use a host callback for both external links and browser authorization.
    ///
    /// Mail links call this on the application event loop; authorization calls
    /// it on a worker thread. Hosts must marshal native API calls to their
    /// required thread. Return promptly after handing the URL to the host,
    /// without waiting for the browser to close. Errors are shown to the user;
    /// a failed host callback never falls back to a desktop launcher.
    pub fn new(opener: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static) -> Self {
        Self {
            handler: Some(Arc::new(opener)),
            authorization: None,
        }
    }

    /// Open browser authorization in a host session instead, such as iOS's
    /// ASWebAuthenticationSession, which returns the provider's redirect to
    /// the app. Mail links keep the other handler.
    ///
    /// The callback runs on a worker thread with the provider's HTTPS address
    /// and must return once the session has been handed to the host.
    pub fn with_authorization(
        mut self,
        authorize: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.authorization = Some(Arc::new(authorize));
        self
    }

    pub(super) fn open_external(&self, url: &str) -> Result<(), String> {
        match &self.handler {
            Some(opener) => opener(url),
            None => webbrowser::open(url).map_err(|error| error.to_string()),
        }
    }

    /// Open a web page an online service gave, such as a payment page. Only
    /// an HTTPS address opens: another scheme could start any program the
    /// system has registered for it.
    pub(super) fn open_web_page(&self, url: &str) -> Result<(), String> {
        let address =
            url::Url::parse(url).map_err(|_| "The page's address is invalid".to_owned())?;
        if address.scheme() != "https" || address.host_str().is_none() {
            return Err("The page's address isn't an HTTPS address".into());
        }
        self.open_external(address.as_str())
    }

    /// Call the number a message links to. Nothing but a `tel:` address opens a program this
    /// way. `failed` hears of what goes wrong after this returned.
    pub(super) fn open_number(
        &self,
        url: &str,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Result<(), String> {
        let address = address_for(NUMBERS, url)?;
        match &self.handler {
            Some(opener) => opener(address.as_str()),
            None => open_program(address, failed),
        }
    }

    pub(super) fn open_authorization(&self, url: &str) -> Result<(), String> {
        let address = url::Url::parse(url).map_err(|_| "Sign-in address is invalid".to_owned())?;
        if address.scheme() != "https" || address.host_str().is_none() {
            return Err("Sign-in requires an HTTPS address".into());
        }
        match self.authorization.as_ref().or(self.handler.as_ref()) {
            Some(opener) => opener(address.as_str()),
            None => open_system_authorization(&address),
        }
    }
}

/// The schemes of the addresses that open a program for a message, and for the agents' page.
const NUMBERS: &[&str] = &["tel"];
#[cfg(desktop)]
const AGENTS_APPS: &[&str] = &["vscode", "lmstudio"];

/// Whether `url` is a number to call.
pub(super) fn is_number(url: &str) -> bool {
    address_for(NUMBERS, url).is_ok()
}

/// Open a link the app made to an agent's app, for its own review of the server. `failed` hears
/// of what goes wrong after this returned.
#[cfg(desktop)]
pub(super) fn open_agents_app(
    url: &str,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    open_program(address_for(AGENTS_APPS, url)?, failed)
}

/// `url`, if it has one of `schemes`. Another could start any program the system has for it.
fn address_for(schemes: &[&str], url: &str) -> Result<url::Url, String> {
    url::Url::parse(url.trim())
        .ok()
        .filter(|address| schemes.contains(&address.scheme()))
        .ok_or_else(|| "unsupported link type".to_owned())
}

/// Open `address` in the program the system has for it.
fn open_program(
    address: url::Url,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    #[cfg(all(linux_desktop, feature = "flatpak"))]
    {
        // The desktop may ask which program to use first.
        std::thread::Builder::new()
            .name("flectar-mail-program".into())
            .spawn(move || {
                if let Err(error) = open_address(&address) {
                    failed(error);
                }
            })
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
    #[cfg(not(all(linux_desktop, feature = "flatpak")))]
    {
        // The program is started before this returns.
        drop(failed);
        webbrowser::open(address.as_str()).map_err(|error| error.to_string())
    }
}

#[cfg(linux_desktop)]
use std::process::{Command, Stdio};

#[cfg(linux_desktop)]
pub(super) fn quiet_command(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(linux_desktop)]
pub(super) fn launch(mut command: Command) -> Result<(), String> {
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    // xdg-open may exit before the browser starts, or live as long as the browser.
    // Detect immediate failures, but never block authorization on a browser exit.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("the launcher ended with {status}")),
            Err(error) => return Err(error.to_string()),
            Ok(None) if std::time::Instant::now() >= deadline => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
    }
}

#[cfg(linux_desktop)]
fn open_with_desktop_portal(address: &url::Url) -> Result<(), String> {
    let address = address.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async move {
        tokio::time::timeout(std::time::Duration::from_secs(5), async move {
            let request = ashpd::desktop::open_uri::OpenFileRequest::default()
                .send_uri(&address)
                .await
                .map_err(|error| error.to_string())?;
            request.response().map_err(|error| error.to_string())
        })
        .await
        .map_err(|_| "desktop portal did not respond".to_owned())?
    })
}

/// What became of a page the desktop was asked to open.
#[cfg(all(linux_desktop, any(test, feature = "flatpak")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Handed {
    Opened,
    /// The person chose no program for it.
    Cancelled,
}

/// Have the desktop open `page`, a file open for reading alone, outside the Flatpak. Until the
/// person has picked the same program a few times, it asks which one to use, so this returns
/// only after the answer.
#[cfg(all(linux_desktop, feature = "flatpak"))]
pub(super) fn open_page(page: &std::fs::File) -> Result<Handed, String> {
    answer(ashpd::desktop::open_uri::OpenFileRequest::default().send_file(page))
}

/// Have the desktop open `address` in a program outside the Flatpak, as [`open_page`] does.
#[cfg(all(linux_desktop, feature = "flatpak"))]
fn open_address(address: &url::Url) -> Result<Handed, String> {
    answer(ashpd::desktop::open_uri::OpenFileRequest::default().send_uri(address))
}

/// Wait for what the person answers to `request`.
#[cfg(all(linux_desktop, feature = "flatpak"))]
fn answer(
    request: impl Future<Output = ashpd::Result<ashpd::desktop::Request<()>>>,
) -> Result<Handed, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?
        .block_on(answered(
            request,
            crate::flatpak_secrets::portal_restarted(),
        ))
}

/// What became of `request`, which is lost when the portal has `restarted`.
#[cfg(all(linux_desktop, any(test, feature = "flatpak")))]
async fn answered(
    request: impl Future<Output = ashpd::Result<ashpd::desktop::Request<()>>>,
    restarted: impl Future<Output = ()>,
) -> Result<Handed, String> {
    use ashpd::desktop::ResponseError;
    use futures_util::future::{Either, select};
    use std::pin::pin;

    /// A question nobody answers for so long is no longer of use, and the page holds mail. A
    /// desktop that never shows its question looks the same from here, so nothing is told.
    const LONGEST_QUESTION: std::time::Duration = std::time::Duration::from_secs(60 * 60);

    let request = pin!(request);
    let restarted = pin!(restarted);
    let answered = tokio::time::timeout(LONGEST_QUESTION, select(request, restarted));
    let answer = match answered.await {
        Ok(Either::Left((request, _))) => request.and_then(|request| request.response()),
        Ok(Either::Right(_)) => Err(ashpd::Error::NoResponse),
        Err(_) => return Ok(Handed::Cancelled),
    };
    match answer {
        Ok(()) => Ok(Handed::Opened),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(Handed::Cancelled),
        Err(error) => Err(error.to_string()),
    }
}

fn open_system_authorization(address: &url::Url) -> Result<(), String> {
    let url = address.as_str();
    #[cfg(linux_desktop)]
    {
        // The portal is the reliable route from AppImages and desktop
        // containers to the user's host browser. Keep command-based fallbacks
        // for minimal desktops that do not run xdg-desktop-portal.
        if open_with_desktop_portal(address).is_ok() {
            return Ok(());
        }
        let mut xdg = quiet_command("xdg-open");
        xdg.arg(url);
        if launch(xdg).is_ok() {
            return Ok(());
        }
        let mut gio = quiet_command("gio");
        gio.args(["open", url]);
        launch(gio).map_err(|_| "Could not open the default browser".into())
    }
    #[cfg(not(linux_desktop))]
    webbrowser::open(url).map_err(|e| e.to_string())
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use crate::mail_render_projection::open_email_link;
    use std::sync::Mutex;

    #[test]
    fn mail_links_preserve_allowed_addresses_and_reject_other_schemes() {
        let addresses = Arc::new(Mutex::new(Vec::new()));
        let recorded = addresses.clone();
        let opener = ExternalUrlOpener::new(move |url| {
            recorded.lock().unwrap().push(url.to_owned());
            Ok(())
        });
        let allowed = [
            "http://example.com/path?q=1#part",
            "https://example.com/a%20b?x=1&y=2",
            "HTTPS://example.com/",
            "mailto:person@example.com?subject=Hello%20there",
            "tel:+123456789",
        ];
        for url in allowed {
            open_email_link(&opener, &format!("  {url}\n")).unwrap();
        }
        for url in [
            "",
            "example.com",
            "/relative/path",
            "#fragment",
            "--help",
            "javascript:alert(1)",
            "data:text/html,hello",
            "file:///tmp/message.html",
            "intent://example.com",
            "https://bank.example@phish.example/",
            "https://user:secret@phish.example/login",
            "http://:secret@phish.example/",
            "https://bank.example@phish.example:99999/",
        ] {
            assert!(open_email_link(&opener, url).is_err(), "{url}");
        }
        assert_eq!(*addresses.lock().unwrap(), allowed);
    }

    #[cfg(linux_desktop)]
    #[tokio::test(start_paused = true)]
    async fn a_cancel_is_no_error_and_no_question_lasts_longer_than_an_hour() {
        use ashpd::desktop::ResponseError;
        use std::future::{pending, ready};

        let error = |error| ready(Err(ashpd::Error::Response(error)));
        let cancelled = answered(error(ResponseError::Cancelled), pending()).await;
        assert_eq!(cancelled, Ok(Handed::Cancelled));
        assert!(
            answered(error(ResponseError::Other), pending())
                .await
                .is_err()
        );
        assert!(answered(pending(), ready(())).await.is_err());

        let asked = tokio::time::Instant::now();
        assert_eq!(answered(pending(), pending()).await, Ok(Handed::Cancelled));
        assert_eq!(asked.elapsed().as_secs(), 60 * 60);
    }

    #[test]
    fn a_message_opens_no_program_but_the_one_for_numbers() {
        let called = Arc::new(Mutex::new(Vec::new()));
        let recorded = called.clone();
        let opener = ExternalUrlOpener::new(move |url| {
            recorded.lock().unwrap().push(url.to_owned());
            Ok(())
        });
        let call = |url: &str| opener.open_number(url, |_| {});
        for url in ["tel:+123456789", " TEL:+1-555-0100;ext=7\n"] {
            assert!(is_number(url), "{url}");
            call(url).unwrap();
        }
        let vscode = "vscode:mcp/install?%7B%22name%22%3A%22flectar%22%7D";
        let lm_studio = "lmstudio://add_mcp?name=flectar&config=e30=";
        for url in [
            vscode,
            lm_studio,
            "",
            "tel",
            "telx:1",
            "+123456789",
            "https://example.com/",
            "mailto:person@example.com",
            "file:///tmp/message.html",
            "ssh://example.com/",
            "sms:+123456789",
            "javascript:alert(1)",
        ] {
            assert!(!is_number(url) && call(url).is_err(), "{url}");
        }
        assert_eq!(
            *called.lock().unwrap(),
            ["tel:+123456789", "tel:+1-555-0100;ext=7"]
        );

        // Nor does a link in a message reach the agents' apps the way other links go.
        for url in [vscode, lm_studio] {
            assert!(open_email_link(&opener, url).is_err(), "{url}");
        }
        #[cfg(desktop)]
        {
            for url in [vscode, lm_studio] {
                assert!(address_for(AGENTS_APPS, url).is_ok(), "{url}");
            }
            for url in ["tel:+123456789", "https://example.com/", "vscodium:mcp"] {
                assert!(open_agents_app(url, |_| {}).is_err(), "{url}");
            }
        }
    }

    #[test]
    fn authorization_validates_before_dispatch_for_default_and_custom_openers() {
        let custom = ExternalUrlOpener::new(|_| panic!("invalid authorization reached the host"));
        for opener in [ExternalUrlOpener::default(), custom] {
            for url in [
                "http://example.com/",
                "file:///tmp/test",
                "mailto:person@example.com",
                "javascript:alert(1)",
                "--help",
                "https://",
                "https://[invalid]/",
                "/relative/path",
            ] {
                assert!(opener.open_authorization(url).is_err(), "{url}");
            }
        }
    }

    #[test]
    fn web_pages_open_only_over_https() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let seen = opened.clone();
        let opener = ExternalUrlOpener::new(move |url| {
            seen.lock().unwrap().push(url.to_owned());
            Ok(())
        });
        assert!(opener.open_web_page("https://pay.example.com/c/1").is_ok());
        for url in [
            "http://pay.example.com/c/1",
            "file:///etc/passwd",
            "ms-msdt:/id",
            "https://",
            "not a url",
        ] {
            assert!(opener.open_web_page(url).is_err(), "{url}");
        }
        assert_eq!(*opened.lock().unwrap(), ["https://pay.example.com/c/1"]);
    }

    #[test]
    fn a_sign_in_session_takes_authorization_but_not_mail_links() {
        let links = Arc::new(Mutex::new(Vec::new()));
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let (recorded_link, recorded_session) = (links.clone(), sessions.clone());
        let opener = ExternalUrlOpener::new(move |url| {
            recorded_link.lock().unwrap().push(url.to_owned());
            Ok(())
        })
        .with_authorization(move |url| {
            recorded_session.lock().unwrap().push(url.to_owned());
            Ok(())
        });
        open_email_link(&opener, "https://example.com/mail").unwrap();
        opener
            .open_authorization("https://example.com/sign-in?state=s")
            .unwrap();
        // Addresses are still checked before the session sees them.
        assert!(opener.open_authorization("http://example.com/").is_err());
        assert_eq!(*links.lock().unwrap(), ["https://example.com/mail"]);
        assert_eq!(
            *sessions.lock().unwrap(),
            ["https://example.com/sign-in?state=s"]
        );
    }

    #[test]
    fn authorization_and_mail_share_the_host_across_threads() {
        let addresses = Arc::new(Mutex::new(Vec::new()));
        let recorded = addresses.clone();
        let opener = ExternalUrlOpener::new(move |url| {
            recorded.lock().unwrap().push(url.to_owned());
            Ok(())
        });
        open_email_link(&opener, "https://example.com/mail").unwrap();
        let worker_opener = opener.clone();
        std::thread::spawn(move || {
            worker_opener
                .open_authorization("HTTPS://EXAMPLE.COM/sign-in?state=a%2Bb&code_challenge=c")
        })
        .join()
        .unwrap()
        .unwrap();
        assert_eq!(
            *addresses.lock().unwrap(),
            [
                "https://example.com/mail",
                "https://example.com/sign-in?state=a%2Bb&code_challenge=c",
            ]
        );
    }

    #[test]
    fn host_errors_propagate_without_fallback_or_global_registration() {
        let first = ExternalUrlOpener::new(|_| Err("first host unavailable".into()));
        let second = ExternalUrlOpener::new(|_| Err("second host unavailable".into()));
        for (opener, expected) in [
            (first, "first host unavailable"),
            (second, "second host unavailable"),
        ] {
            assert_eq!(
                open_email_link(&opener, "https://example.com/"),
                Err(expected.to_owned())
            );
            assert_eq!(
                opener.open_authorization("https://example.com/"),
                Err(expected.to_owned())
            );
        }
    }
}

#[cfg(all(test, linux_desktop))]
mod tests {
    use super::*;
    #[test]
    fn detects_launcher_failure() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 3"]);
        assert!(launch(command).is_err());
    }
    #[test]
    fn detects_launcher_success() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 0"]);
        assert!(launch(command).is_ok());
    }
    #[test]
    fn foreground_browser_does_not_hold_up_authorization() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 2"]);
        let start = std::time::Instant::now();
        assert!(launch(command).is_ok());
        assert!(start.elapsed() < std::time::Duration::from_millis(1800));
    }
}
