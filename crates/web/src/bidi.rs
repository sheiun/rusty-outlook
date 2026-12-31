//! Sign-in through a Firefox-family browser over WebDriver BiDi. The browser
//! gets a disposable profile and a random loopback port. Firefox allows one
//! session per process, which is claimed as soon as the port opens.
use base64::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::ErrorKind,
    net::{Ipv4Addr, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket};
use url::Url;

use crate::{
    Error, Result,
    browser::{SignInCapture, Step, cookie_hosts, step},
    profile::Profile,
    vault::StoredCookie,
};

/// No first-run pages, restored tabs, prompts, saved passwords or background
/// connections in the disposable profile.
const PREFS: &str = r#"user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.startup.page", 0);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("browser.warnOnQuit", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("datareporting.policy.dataSubmissionPolicyBypassNotification", true);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
user_pref("network.captive-portal-service.enabled", false);
user_pref("network.connectivity-service.enabled", false);
user_pref("network.http.speculative-parallel-limit", 0);
user_pref("network.dns.disablePrefetch", true);
user_pref("signon.rememberSignons", false);
user_pref("zen.welcome-screen.seen", true);
"#;

/// Written by Firefox into its profile once the remote agent listens.
const PORT_FILE: &str = "WebDriverBiDiServer.json";

struct Bidi {
    child: Child,
    socket: Option<WebSocket<TcpStream>>,
    cancelled: Arc<AtomicBool>,
    serial: u64,
    /// Events that arrived while waiting for a command reply.
    events: VecDeque<Value>,
    _profile: Profile,
}

impl Bidi {
    fn launch(
        binary: &Path,
        profile: Profile,
        cancelled: Arc<AtomicBool>,
        headless: bool,
    ) -> Result<Self> {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Browser);
        }
        fs::write(profile.path.join("user.js"), PREFS).map_err(|_| Error::Profile)?;
        let mut command = Command::new(binary);
        command
            .arg("--remote-debugging-port=0")
            .arg("--profile")
            .arg(&profile.path)
            .args(["--no-remote", "--new-instance"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if headless {
            command.arg("--headless");
        } else if cfg!(target_os = "macos") {
            command.arg("-foreground");
        }
        let child = command
            .arg("about:blank")
            .spawn()
            .map_err(|_| Error::Browser)?;
        // From here on, Drop stops the child on every error path.
        let mut bidi = Self {
            child,
            socket: None,
            cancelled,
            serial: 0,
            events: VecDeque::new(),
            _profile: profile,
        };
        bidi.connect()?;
        Ok(bidi)
    }

    fn connect(&mut self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let file = self._profile.path.join(PORT_FILE);
        let port = loop {
            // The file can be observed before its contents are complete.
            if let Some(port) = fs::read(&file)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|info| info["ws_port"].as_u64())
                .and_then(|port| u16::try_from(port).ok())
            {
                break port;
            }
            if self.cancelled.load(Ordering::Relaxed)
                || Instant::now() >= deadline
                || !matches!(self.child.try_wait(), Ok(None))
            {
                return Err(Error::Browser);
            }
            thread::sleep(Duration::from_millis(25));
        };
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(|_| Error::Browser)?;
        let timeout = |time| {
            stream
                .set_read_timeout(Some(time))
                .and_then(|()| stream.set_write_timeout(Some(Duration::from_secs(5))))
                .map_err(|_| Error::Browser)
        };
        timeout(Duration::from_secs(5))?;
        let handle = stream.try_clone().map_err(|_| Error::Browser)?;
        let (socket, _) = tungstenite::client(format!("ws://127.0.0.1:{port}/session"), handle)
            .map_err(|_| Error::Browser)?;
        // Short reads keep cancellation responsive. Partial frames stay buffered.
        timeout(Duration::from_millis(150))?;
        self.socket = Some(socket);
        Ok(())
    }

    fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.serial += 1;
        let frame = json!({"id":self.serial,"method":method,"params":params}).to_string();
        self.socket
            .as_mut()
            .ok_or(Error::Browser)?
            .send(Message::text(frame))
            .map_err(|_| Error::Browser)?;
        Ok(self.serial)
    }

    fn read(&mut self, deadline: Instant) -> Result<Value> {
        loop {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err(Error::Browser);
            }
            if Instant::now() >= deadline {
                return Err(Error::Offline);
            }
            match self.socket.as_mut().ok_or(Error::Browser)?.read() {
                Ok(Message::Text(text)) => {
                    return serde_json::from_str(text.as_str()).map_err(|_| Error::Browser);
                }
                Ok(Message::Close(_)) => return Err(Error::Browser),
                Ok(_) => (),
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) => {}
                Err(_) => return Err(Error::Browser),
            }
        }
    }

    fn next(&mut self, deadline: Instant) -> Result<Value> {
        match self.events.pop_front() {
            Some(event) => Ok(event),
            None => self.read(deadline),
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let mut message = self.read(deadline).map_err(|_| Error::Browser)?;
            if message["id"] == id {
                return if message["type"] == "success" {
                    Ok(message["result"].take())
                } else {
                    Err(Error::Browser)
                };
            }
            if message["method"].is_string() {
                self.events.push_back(message);
            }
        }
    }

    /// The one tab used for sign-in. Anything else the browser opened is closed.
    fn only_tab(&mut self) -> Result<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let tree = self.call("browsingContext.getTree", json!({"maxDepth":0}))?;
            let mut tabs = tree["contexts"]
                .as_array()
                .ok_or(Error::Browser)?
                .iter()
                .filter_map(|c| c["context"].as_str().map(String::from));
            if let Some(tab) = tabs.next() {
                for extra in tabs {
                    self.call("browsingContext.close", json!({"context":extra}))?;
                }
                return Ok(tab);
            }
            if Instant::now() >= deadline {
                return Err(Error::Browser);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Bidi {
    fn drop(&mut self) {
        if self.send("browser.close", json!({})).is_ok() {
            for _ in 0..60 {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn sign_in(
    binary: &Path,
    profile: Profile,
    cancelled: Arc<AtomicBool>,
    authorize_url: &Url,
    redirect_uri: &Url,
    headless: bool,
) -> Result<SignInCapture> {
    let mut bidi = Bidi::launch(binary, profile, cancelled, headless)?;
    let session = bidi.call("session.new", json!({"capabilities":{}}))?;
    let user_agent = session["capabilities"]["userAgent"]
        .as_str()
        .filter(|ua| !ua.is_empty())
        .map(String::from);
    let tab = bidi.only_tab()?;
    bidi.call(
        "session.subscribe",
        json!({"events":[
            "network.beforeRequestSent",
            "network.fetchError",
            "browsingContext.contextCreated",
            "browsingContext.contextDestroyed"
        ]}),
    )?;
    bidi.call(
        "network.addIntercept",
        json!({"phases":["beforeRequestSent"]}),
    )?;
    let nav = bidi.send(
        "browsingContext.navigate",
        json!({"context":tab,"url":authorize_url.as_str(),"wait":"none"}),
    )?;

    let deadline = Instant::now() + Duration::from_secs(if headless { 15 } else { 900 });
    let callback_url = loop {
        let event = match bidi.next(deadline) {
            Err(Error::Offline) if !headless => return Err(Error::LoginTimeout),
            result => result?,
        };
        if event["id"] == nav && event["type"] == "error" {
            return Err(Error::Offline);
        }
        // Other replies belong to continue, fail or close commands. A request
        // or tab can disappear before its command arrives, which is harmless.
        let p = &event["params"];
        let main = p["context"] == tab.as_str();
        match event["method"].as_str() {
            Some("network.beforeRequestSent") if p["isBlocked"] == true => {
                let request = json!({"request":p["request"]["request"]});
                // Only documents carry a navigation. The sign-in page chooses
                // its own scripts, styles and service calls.
                if p["navigation"].is_null() {
                    bidi.send("network.continueRequest", request)?;
                    continue;
                }
                let url = p["request"]["url"].as_str().ok_or(Error::Browser)?;
                match step(url, main, authorize_url, redirect_uri, headless)? {
                    Step::Continue => bidi.send("network.continueRequest", request)?,
                    Step::Block => bidi.send("network.failRequest", request)?,
                    Step::Callback => {
                        let url = Url::parse(url).map_err(|_| Error::Protocol)?;
                        // The code never reaches Outlook's own page.
                        bidi.send("network.failRequest", request)?;
                        break url;
                    }
                };
            }
            // A replaced navigation reports NS_BINDING_ABORTED.
            Some("network.fetchError")
                if main && !p["navigation"].is_null() && p["errorText"] != "NS_BINDING_ABORTED" =>
            {
                return Err(Error::Offline);
            }
            Some("browsingContext.contextCreated") if p["parent"].is_null() && !main => {
                bidi.send("browsingContext.close", json!({"context":p["context"]}))?;
            }
            Some("browsingContext.contextDestroyed") if main => return Err(Error::Browser),
            _ => (),
        }
    };

    let hosts = cookie_hosts(authorize_url, redirect_uri, headless);
    let jar = bidi.call("storage.getCookies", json!({}))?;
    let cookies = jar["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(cookie)
        .filter(|c| c.path == "/" && hosts.iter().any(|host| sent_to(c, host)))
        .collect();
    // Dropping the browser waits for it to exit before the caller deletes the
    // disposable profile directory.
    drop(bidi);
    Ok(SignInCapture {
        callback_url,
        cookies,
        user_agent,
    })
}

fn sent_to(cookie: &StoredCookie, host: &str) -> bool {
    host == cookie.domain
        || !cookie.host_only
            && host
                .strip_suffix(cookie.domain.as_str())
                .is_some_and(|rest| rest.ends_with('.'))
}

fn cookie(c: &Value) -> Option<StoredCookie> {
    let name = c["name"].as_str().filter(|name| !name.is_empty())?;
    let raw_domain = c["domain"].as_str()?;
    let value = c["value"]["value"].as_str()?;
    let value = match c["value"]["type"].as_str()? {
        "string" => value.to_owned(),
        "base64" => String::from_utf8(BASE64_STANDARD.decode(value).ok()?).ok()?,
        _ => return None,
    };
    Some(StoredCookie {
        domain: raw_domain.trim_start_matches('.').to_ascii_lowercase(),
        path: c["path"].as_str().unwrap_or("/").to_owned(),
        name: name.to_owned(),
        value,
        expires_at: c["expiry"].as_i64().filter(|e| *e > 0),
        secure: c["secure"].as_bool().unwrap_or(false),
        http_only: c["httpOnly"].as_bool().unwrap_or(false),
        host_only: !raw_domain.starts_with('.'),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_decode_and_match_only_their_hosts() {
        let read = |domain: &str, value: Value| {
            cookie(&json!({"name":"n","domain":domain,"path":"/","value":value,"expiry":9}))
        };
        let shared = read(".Example.com", json!({"type":"string","value":"a"})).unwrap();
        assert_eq!((shared.value.as_str(), shared.expires_at), ("a", Some(9)));
        assert!(sent_to(&shared, "example.com") && sent_to(&shared, "login.example.com"));
        assert!(!sent_to(&shared, "badexample.com"));
        let host = read("example.com", json!({"type":"base64","value":"Yg=="})).unwrap();
        assert_eq!(host.value, "b");
        assert!(sent_to(&host, "example.com") && !sent_to(&host, "login.example.com"));
        assert!(read("example.com", json!({"type":"base64","value":"/w=="})).is_none());
    }
}
