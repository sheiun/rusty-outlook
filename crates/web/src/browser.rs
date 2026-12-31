//! Ephemeral browser helper used solely for interactive Microsoft sign-in
//! and MFA under ADR 0016. Captures the OAuth2 PKCE callback URL and Entra
//! session cookies, then immediately closes the browser and deletes the
//! temporary profile directory. Chromium is driven here over CDP; the
//! Firefox family is driven by [`bidi`] under ADR 0021.

use base64::prelude::*;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use url::Url;

use crate::{
    Error, Result, bidi,
    installed::Engine as Family,
    navigation::{Destination, denied, destination},
    pipe::Pipe,
    profile::Profile,
    vault::StoredCookie,
};

const INERT_POLICY: &str =
    "default-src 'none'; connect-src 'none'; base-uri 'none'; form-action 'none'";

pub(super) struct SignInCapture {
    pub(super) callback_url: Url,
    pub(super) cookies: Vec<StoredCookie>,
    pub(super) user_agent: Option<String>,
}

const OUTLOOK_HOSTS: [&str; 2] = ["outlook.office.com", "outlook.cloud.microsoft"];

/// Hosts whose session cookies are captured after sign-in.
pub(super) fn cookie_hosts(authorize: &Url, redirect: &Url, headless: bool) -> Vec<String> {
    [authorize, redirect]
        .into_iter()
        .filter_map(|url| url.host_str().map(String::from))
        .chain(
            OUTLOOK_HOSTS
                .into_iter()
                .filter(|_| !headless)
                .map(String::from),
        )
        .collect()
}

/// What to do with a document request in the sign-in browser.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Continue,
    Block,
    Callback,
}

/// One policy for both browser engines. `headless` is only used by loopback
/// tests, which may load documents from their own authorize origin.
pub(super) fn step(
    url: &str,
    main: bool,
    authorize: &Url,
    redirect: &Url,
    headless: bool,
) -> Result<Step> {
    if denied(url) {
        return Err(Error::AccessDenied);
    }
    if let Ok(parsed) = Url::parse(url) {
        if main && parsed.origin() == redirect.origin() && parsed.path() == redirect.path() {
            return Ok(Step::Callback);
        }
        if headless && parsed.origin() == authorize.origin() {
            return Ok(Step::Continue);
        }
    }
    Ok(match destination(url, true, main)? {
        Destination::Login => Step::Continue,
        Destination::Outlook | Destination::Block => Step::Block,
    })
}

pub(super) struct Browser {
    pipe: Pipe,
    session: String,
}

fn field(data: &Value, key: &str) -> Result<String> {
    data[key].as_str().map(String::from).ok_or(Error::Browser)
}

impl Browser {
    pub(super) fn interactive_pkce(
        (engine, binary): (Family, &Path),
        cancelled: Arc<AtomicBool>,
        authorize_url: &Url,
        redirect_uri: &Url,
        headless: bool,
    ) -> Result<SignInCapture> {
        let temp = tempfile::Builder::new()
            .prefix("rusty-outlook-signin-")
            .tempdir()
            .map_err(|_| Error::Profile)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700));
        }
        let profile = Profile::at(&temp.path().join("rusty-outlook"))?;
        if engine == Family::Firefox {
            return bidi::sign_in(
                binary,
                profile,
                cancelled,
                authorize_url,
                redirect_uri,
                headless,
            );
        }
        let pipe = Pipe::launch(binary, profile, cancelled, headless)?;
        let mut browser = Self::attach(pipe)?;
        let user_agent = browser
            .pipe
            .call(None, "Browser.getVersion", json!({}))
            .ok()
            .and_then(|v| v["userAgent"].as_str().map(String::from))
            .filter(|ua| !ua.is_empty() && !ua.contains("HeadlessChrome"));

        browser.call("Page.enable", json!({}))?;
        browser.call("Network.enable", json!({}))?;
        let tree = browser.call("Page.getFrameTree", json!({}))?;
        let main_frame = field(&tree["frameTree"]["frame"], "id")?;
        browser.call("Network.setBypassServiceWorker", json!({"bypass":true}))?;
        browser.call("Network.setCacheDisabled", json!({"cacheDisabled":true}))?;
        let patterns = json!([
            {"urlPattern":"*","resourceType":"Document","requestStage":"Request"}
        ]);
        browser.call("Fetch.enable", json!({"patterns":patterns}))?;
        let nav = browser.pipe.send(
            Some(&browser.session),
            "Page.navigate",
            json!({"url": authorize_url.as_str()}),
        )?;

        let deadline = Instant::now() + Duration::from_secs(if headless { 15 } else { 900 });
        let mut fulfilled_callback = false;

        loop {
            let event = match browser.pipe.next(deadline) {
                Err(Error::Offline) if !headless => return Err(Error::LoginTimeout),
                result => result?,
            };
            if event["id"] == nav
                && (!event["result"]["errorText"].is_null() || !event["error"].is_null())
            {
                return Err(Error::Offline);
            }
            if !event["error"].is_null() {
                return Err(Error::Browser);
            }
            let p = &event["params"];
            match event["method"].as_str() {
                Some("Fetch.requestPaused") => {
                    let request = &p["requestId"];
                    if !p["responseErrorReason"].is_null() {
                        return Err(Error::Offline);
                    }
                    let raw_url = p["request"]["url"].as_str().ok_or(Error::Browser)?;
                    let main = p["frameId"] == main_frame;
                    let next = step(raw_url, main, authorize_url, redirect_uri, headless);
                    match next {
                        Ok(Step::Continue) => {
                            browser.pipe.send(
                                Some(&browser.session),
                                "Fetch.continueRequest",
                                json!({"requestId": request}),
                            )?;
                        }
                        Ok(Step::Block) => browser.block(request)?,
                        Ok(Step::Callback) => {
                            fulfilled_callback = true;
                            browser.document(
                                request,
                                INERT_POLICY,
                                "<!doctype html><meta charset=utf-8><title>Rusty Outlook</title><p>Sign-in complete.</p>",
                            )?;
                        }
                        Err(error) => {
                            browser.block(request)?;
                            return Err(error);
                        }
                    }
                }
                Some("Page.frameNavigated") if p["frame"]["parentId"].is_null() => {
                    let frame = &p["frame"];
                    let url = field(frame, "url")?;
                    if denied(&url) {
                        return Err(Error::AccessDenied);
                    }
                    if frame["unreachableUrl"].is_string() {
                        return Err(Error::Offline);
                    }
                    if frame["id"] != main_frame {
                        return Err(Error::Browser);
                    }
                    if fulfilled_callback {
                        break;
                    }
                }
                _ => (),
            }
        }

        let href = browser.call(
            "Runtime.evaluate",
            json!({"expression":"location.href","returnByValue":true}),
        )?;
        let callback_url = href["result"]["value"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .ok_or(Error::Protocol)?;

        let mut cookie_urls: Vec<String> = [authorize_url, redirect_uri]
            .map(|url| format!("{}/", url.origin().ascii_serialization()))
            .into();
        if !headless {
            cookie_urls.extend(OUTLOOK_HOSTS.map(|host| format!("https://{host}/")));
        }
        let cdp_cookies = browser.call("Network.getCookies", json!({"urls": cookie_urls}))?;
        let mut cookies = Vec::new();
        for c in cdp_cookies["cookies"].as_array().into_iter().flatten() {
            let (Some(raw_domain), Some(name), Some(value)) = (
                c["domain"].as_str(),
                c["name"].as_str(),
                c["value"].as_str(),
            ) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let host_only = !raw_domain.starts_with('.');
            let domain = raw_domain.trim_start_matches('.').to_ascii_lowercase();
            let path = c["path"].as_str().unwrap_or("/").to_owned();
            let expires_at = c["expires"]
                .as_f64()
                .filter(|e| *e > 0.0 && e.is_finite())
                .map(|e| e as i64);
            cookies.push(StoredCookie {
                domain,
                path,
                name: name.to_owned(),
                value: value.to_owned(),
                expires_at,
                secure: c["secure"].as_bool().unwrap_or(false),
                http_only: c["httpOnly"].as_bool().unwrap_or(false),
                host_only,
            });
        }
        // Drop `browser` before `temp` so Chromium exits cleanly before the
        // ephemeral profile directory is deleted.
        drop(browser);
        Ok(SignInCapture {
            callback_url,
            cookies,
            user_agent,
        })
    }

    fn attach(mut pipe: Pipe) -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let target = loop {
            let result = pipe.call(None, "Target.getTargets", json!({}))?;
            let mut pages = result["targetInfos"]
                .as_array()
                .ok_or(Error::Browser)?
                .iter()
                .filter(|t| t["type"] == "page");
            if let Some(info) = pages.next() {
                if pages.next().is_some() || info["url"] != "about:blank" {
                    return Err(Error::Browser);
                }
                break field(info, "targetId")?;
            }
            if Instant::now() >= deadline {
                return Err(Error::Browser);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        pipe.watch_pages(&target)?;
        let result = pipe.call(
            None,
            "Target.attachToTarget",
            json!({"targetId":target,"flatten":true}),
        )?;
        let session = field(&result, "sessionId")?;
        pipe.call(
            Some(&session),
            "Target.setAutoAttach",
            json!({
                "autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true,
                "filter":[{"type":"page"}]
            }),
        )?;
        Ok(Self { pipe, session })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.pipe.call(Some(&self.session), method, params)
    }

    fn block(&mut self, request: &Value) -> Result<()> {
        self.pipe.send(
            Some(&self.session),
            "Fetch.failRequest",
            json!({"requestId":request,"errorReason":"BlockedByClient"}),
        )?;
        Ok(())
    }

    fn document(&mut self, request: &Value, policy: &str, body: &str) -> Result<()> {
        let document = json!({
            "requestId":request,"responseCode":200,
            "responseHeaders":[
                {"name":"Content-Type","value":"text/html; charset=utf-8"},
                {"name":"Cache-Control","value":"no-store"},
                {"name":"Content-Security-Policy","value":policy}
            ],"body":BASE64_STANDARD.encode(body)
        });
        self.pipe
            .send(Some(&self.session), "Fetch.fulfillRequest", document)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Pkce, parse_callback};
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    #[test]
    #[ignore = "requires installed Chrome or Chromium and loopback"]
    fn chromium_captures_fragment_code_and_cookies_then_closes() {
        captures_code_and_cookies(Family::Chromium);
    }

    #[test]
    #[ignore = "requires an installed Firefox-family browser and loopback"]
    fn firefox_captures_fragment_code_and_cookies_then_closes() {
        captures_code_and_cookies(Family::Firefox);
    }

    /// A sign-in page with a script and a forbidden frame, then a second hop
    /// that sets a cookie and redirects to the callback.
    fn captures_code_and_cookies(engine: Family) {
        let binary = crate::installed::any(engine).expect("no browser of this engine");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let pkce = Pkce::generate().unwrap();
        let redirect_uri = Url::parse(&format!("{base}/mail/")).unwrap();
        let authorize_url = pkce
            .authorize_url(
                &base,
                "common",
                redirect_uri.as_str(),
                Some("select_account"),
                None,
            )
            .unwrap();
        let location = format!("{base}/mail/#code=synthetic-auth-code&state={}", pkce.state);
        let (paths, seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let mut conn = conn.unwrap();
                let mut buf = [0u8; 4096];
                let n = conn.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let Some(path) = request.split(' ').nth(1) else {
                    continue;
                };
                let path = path.split('?').next().unwrap().to_owned();
                let (head, body) = match path.as_str() {
                    "/common/oauth2/v2.0/authorize" => (
                        "200 OK\r\nContent-Type: text/html".to_owned(),
                        "<iframe src='http://blocked.invalid/'></iframe><script src='/next.js'></script>",
                    ),
                    "/next.js" => (
                        "200 OK\r\nContent-Type: text/javascript".to_owned(),
                        "addEventListener('load', () => { location.href = '/done' })",
                    ),
                    "/done" => (
                        format!(
                            "302 Found\r\nSet-Cookie: ESTSAUTHPERSISTENT=synthetic-90d; Path=/; HttpOnly; Max-Age=7776000\r\nSet-Cookie: scoped=x; Path=/other\r\nLocation: {location}"
                        ),
                        "",
                    ),
                    _ => ("404 Not Found".to_owned(), ""),
                };
                let _ = paths.send(path);
                let _ = write!(
                    conn,
                    "HTTP/1.1 {head}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });

        let capture = Browser::interactive_pkce(
            (engine, &binary),
            Arc::new(AtomicBool::new(false)),
            &authorize_url,
            &redirect_uri,
            true,
        )
        .unwrap();

        assert_eq!(
            parse_callback(&capture.callback_url, &pkce.state).unwrap(),
            "synthetic-auth-code"
        );
        let now = crate::auth::now_unix();
        assert!(capture.cookies.iter().any(|c| {
            c.name == "ESTSAUTHPERSISTENT"
                && c.value == "synthetic-90d"
                && c.http_only
                && c.host_only
                && c.expires_at
                    .is_some_and(|e| (now..now + 7_776_100).contains(&e))
        }));
        assert!(capture.cookies.iter().all(|c| c.name != "scoped"));
        assert_eq!(
            capture.user_agent.is_some_and(|ua| ua.contains("Firefox/")),
            engine == Family::Firefox
        );
        // The code must never be sent to the redirect target.
        assert!(seen.try_iter().all(|path| path != "/mail/"));
    }

    #[test]
    #[ignore = "opens a browser window and contacts Microsoft for 12 seconds"]
    fn default_browser_stays_on_the_real_sign_in_page_until_cancelled() {
        let (engine, binary) = crate::installed::find().unwrap();
        let pkce = Pkce::generate().unwrap();
        let redirect_uri = Url::parse(crate::auth::REDIRECT_URI).unwrap();
        let authorize_url = pkce
            .authorize_url(
                crate::auth::DEFAULT_LOGIN_ORIGIN,
                "common",
                redirect_uri.as_str(),
                Some("select_account"),
                None,
            )
            .unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let wait = Duration::from_secs(12);
        let started = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let result = Browser::interactive_pkce(
            (engine, &binary),
            cancelled,
            &authorize_url,
            &redirect_uri,
            false,
        );
        assert_eq!(result.err(), Some(Error::Browser));
        assert!(started.elapsed() >= wait, "{engine:?} stopped early");
    }
}
