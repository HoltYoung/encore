//! A Chrome of Encore's own, spoken to over a private pipe. It holds the sign-ins
//! for linked accounts, apart from the listener's browser, and can play what the
//! app's own web view cannot.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const NAMES: [&str; 6] = ["google-chrome", "google-chrome-stable", "brave-browser", "microsoft-edge", "vivaldi", "chromium"];

/// What `call` says when the browser took too long.
pub const LATE: &str = "No answer in time.";

pub fn installed() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    NAMES.iter().find_map(|n| std::env::split_paths(&path).map(|d| d.join(n)).find(|p| p.is_file()))
}

/// Close a browser still holding this profile, say after a crash. A second one
/// would only hand its window to the first, out of Encore's reach.
fn leave(profile: &Path) {
    let lock = profile.join("SingletonLock");
    let holder = || {
        let to = std::fs::read_link(&lock).ok()?;
        let pid: i32 = to.to_str()?.rsplit('-').next()?.parse().ok()?;
        let line = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        // The number may belong to something else by now.
        String::from_utf8_lossy(&line).contains(profile.to_str()?).then_some(pid)
    };
    let Some(pid) = holder() else { return };
    unsafe { libc::kill(pid, libc::SIGTERM) };
    for _ in 0..50 {
        if holder().is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

type Pending = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

pub struct Browser {
    child: Mutex<Child>,
    pipe: Mutex<std::fs::File>,
    pending: Pending,
    alive: Arc<AtomicBool>,
    turn: AtomicU64,
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // Closed on exec, so nothing else Encore starts can hold on to the browser.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

impl Browser {
    /// It goes away by itself when the pipe closes, so it cannot outlive Encore.
    /// `window`: show it, opened on this address. Otherwise it stays out of sight.
    pub fn start(profile: &Path, window: Option<&str>) -> Result<Self, String> {
        let exe = installed().ok_or("Linked accounts need Google Chrome on this computer.")?;
        let failed = |e: std::io::Error| format!("The browser for linked accounts could not start: {e}");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(profile).map_err(failed)?;
        }
        leave(profile);
        let (to_read, to_write) = pipe().map_err(failed)?;
        let (from_read, from_write) = pipe().map_err(failed)?;
        let mut cmd = Command::new(exe);
        cmd.arg("--remote-debugging-pipe").arg(format!("--user-data-dir={}", profile.display()));
        cmd.args(["--no-first-run", "--no-default-browser-check", "--autoplay-policy=no-user-gesture-required"]);
        // Encore is the player the desktop should see, and a hidden page must keep up.
        cmd.args(["--disable-features=HardwareMediaKeyHandling,MediaSessionService", "--disable-background-timer-throttling", "--disable-renderer-backgrounding"]);
        if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("GNOME")) {
            // Hidden or not, it has to find the same key to its cookies.
            cmd.arg("--password-store=gnome-libsecret");
        }
        match window {
            Some(url) => cmd.arg("--window-size=1000,760").arg(format!("--app={url}")),
            // Nobody sees the hidden one. Without pictures it is ready in half the time.
            None => cmd.args(["--headless=new", "--window-size=1280,900", "--blink-settings=imagesEnabled=false", "about:blank"]),
        };
        let (r, w) = (to_read.as_raw_fd(), from_write.as_raw_fd());
        unsafe {
            cmd.pre_exec(move || {
                // Out of the way first: either could already sit on 3 or 4.
                let (a, b) = (libc::fcntl(r, libc::F_DUPFD, 10), libc::fcntl(w, libc::F_DUPFD, 10));
                if a < 0 || b < 0 || libc::dup2(a, 3) < 0 || libc::dup2(b, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::close(a);
                libc::close(b);
                Ok(())
            });
        }
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(failed)?;
        drop((to_read, from_write));
        let (pending, alive) = (Pending::default(), Arc::new(AtomicBool::new(true)));
        let (waiting, living, mut from) = (pending.clone(), alive.clone(), std::fs::File::from(from_read));
        std::thread::spawn(move || {
            let (mut buf, mut chunk) = (vec![], vec![0; 1 << 16]);
            while let Ok(n @ 1..) = from.read(&mut chunk) {
                let seen = buf.len();
                buf.extend_from_slice(&chunk[..n]);
                let mut start = 0;
                for i in seen..buf.len() {
                    if buf[i] == 0 {
                        let m: Value = serde_json::from_slice(&buf[start..i]).unwrap_or_default();
                        start = i + 1;
                        if let Some(tx) = m["id"].as_u64().and_then(|id| waiting.lock().unwrap().remove(&id)) {
                            let _ = tx.send(m);
                        }
                    }
                }
                buf.drain(..start);
            }
            living.store(false, Release);
            // Dropping the senders wakes everyone still waiting.
            waiting.lock().unwrap().clear();
        });
        Ok(Self { child: Mutex::new(child), pipe: Mutex::new(to_write.into()), pending, alive, turn: AtomicU64::new(1) })
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Acquire)
    }

    pub fn call(&self, session: Option<&str>, method: &str, params: Value, wait: Duration) -> Result<Value, String> {
        let gone = || "The browser for linked accounts closed.".to_string();
        if !self.alive() {
            return Err(gone());
        }
        let id = self.turn.fetch_add(1, Relaxed);
        let (tx, rx) = channel();
        self.pending.lock().unwrap().insert(id, tx);
        let mut m = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            m["sessionId"] = json!(s);
        }
        let mut bytes = m.to_string().into_bytes();
        bytes.push(0);
        self.pipe.lock().unwrap().write_all(&bytes).map_err(|_| gone())?;
        let mut answer = rx.recv_timeout(wait).map_err(|_| {
            self.pending.lock().unwrap().remove(&id);
            if self.alive() { LATE.into() } else { gone() }
        })?;
        match answer["error"]["message"].as_str() {
            Some(e) => Err(e.into()),
            None => Ok(answer["result"].take()),
        }
    }

    /// Pages that are open: (id, address).
    pub fn pages(&self) -> Result<Vec<(String, String)>, String> {
        let r = self.call(None, "Target.getTargets", json!({}), Duration::from_secs(10))?;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        Ok(r["targetInfos"].as_array().into_iter().flatten().filter(|t| t["type"] == "page").map(|t| (text(&t["targetId"]), text(&t["url"]))).collect())
    }

    pub fn attach(&self, target: &str) -> Result<String, String> {
        let r = self.call(None, "Target.attachToTarget", json!({ "targetId": target, "flatten": true }), Duration::from_secs(10))?;
        r["sessionId"].as_str().map(str::to_string).ok_or("no session".into())
    }

    /// Open a page that runs `script` before anything of its own.
    pub fn open(&self, url: &str, script: &str) -> Result<Page, String> {
        let t = self.call(None, "Target.createTarget", json!({ "url": "about:blank" }), Duration::from_secs(20))?;
        let target = t["targetId"].as_str().unwrap_or_default().to_string();
        let page = Page { session: self.attach(&target)?, target };
        let s = Some(page.session.as_str());
        self.call(s, "Page.enable", json!({}), Duration::from_secs(10))?;
        self.call(s, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": script }), Duration::from_secs(10))?;
        self.call(s, "Page.navigate", json!({ "url": url }), Duration::from_secs(30))?;
        Ok(page)
    }

    /// Run code in a page and wait for what it returns.
    pub fn run(&self, session: &str, code: &str, wait: Duration) -> Result<Value, String> {
        let p = json!({ "expression": format!("(async()=>{{{code}}})()"), "awaitPromise": true, "returnByValue": true });
        let mut r = self.call(Some(session), "Runtime.evaluate", p, wait)?;
        if !r["exceptionDetails"].is_null() {
            let e = &r["exceptionDetails"];
            let text = e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("error");
            return Err(text.lines().next().unwrap_or_default().trim_start_matches("Error: ").into());
        }
        Ok(r["result"]["value"].take())
    }

    pub fn close(&self) {
        // Asked nicely, so that it writes down its cookies.
        let _ = self.call(None, "Browser.close", json!({}), Duration::from_secs(3));
        let mut child = self.child.lock().unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while child.try_wait().is_ok_and(|s| s.is_none()) {
            if Instant::now() > end {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[derive(Clone)]
pub struct Page {
    pub target: String,
    pub session: String,
}
